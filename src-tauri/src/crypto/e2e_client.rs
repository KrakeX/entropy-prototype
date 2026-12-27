//! Reacciones del cliente a los eventos del canal para mantener las claves E2E.
//!
//! Todas las funciones son puras: reciben el estado E2E del canal y devuelven la
//! lista de `ClientMessage` que hay que escribir en el stream QUIC. Así se prueban
//! sin red, y la escritura queda en un solo lugar (`commands`).
//!
//! Flujo (ver `entropy_protocol::e2e`):
//! 1. Al unirme, envío `Offer` con mi token de identidad (nunca el de sesión) a cada participante existente.
//! 2. Al recibir un `Offer`, verifico el token del otro, respondo `Answer` con el
//!    mío y le envío mi clave de emisor envuelta.
//! 3. Al recibir un `Answer`, verifico su token y le envío mi clave de emisor.
//! 4. Al recibir una `SenderKey`, la guardo para descifrar su voz.
//! 5. Si alguien sale, roto mi clave y la reparto a los que quedan.

use entropy_protocol::{
    e2e::{E2eChannel, KeyExchangePayload},
    messages::{ClientMessage, KeyExchangeMessage, KeyExchangeType},
    types::{ChannelId, UserId},
};

fn kex(
    channel_id: ChannelId,
    target: UserId,
    exchange_type: KeyExchangeType,
    payload: KeyExchangePayload,
) -> ClientMessage {
    ClientMessage::KeyExchange(KeyExchangeMessage {
        target_user_id: target,
        // Lo completa el nodo con la identidad autenticada; enviarlo no tiene efecto.
        sender_user_id: None,
        channel_id,
        exchange_type,
        payload: payload.encode(),
    })
}

/// Paso 1: ofertas para los participantes que ya estaban en el canal.
pub fn offers_for(channel_id: ChannelId, my_identity_token: &str, peers: &[UserId]) -> Vec<ClientMessage> {
    peers
        .iter()
        .map(|&peer| {
            kex(
                channel_id,
                peer,
                KeyExchangeType::Offer,
                KeyExchangePayload::Identity { token: my_identity_token.to_string() },
            )
        })
        .collect()
}

/// Pasos 2–4: procesa un `KeyExchangeRelay` y devuelve las respuestas a enviar.
pub fn on_key_exchange(
    e2e: &mut E2eChannel,
    channel_id: ChannelId,
    my_identity_token: &str,
    msg: &KeyExchangeMessage,
    now: i64,
) -> anyhow::Result<Vec<ClientMessage>> {
    anyhow::ensure!(msg.channel_id == channel_id, "intercambio de claves de otro canal");
    let peer = msg
        .sender_user_id
        .ok_or_else(|| anyhow::anyhow!("el nodo no indicó el emisor del intercambio"))?;

    let mut out = Vec::new();
    match KeyExchangePayload::decode(&msg.payload)? {
        KeyExchangePayload::Identity { token } => {
            e2e.accept_peer_token(peer, &token, now)?;
            if msg.exchange_type == KeyExchangeType::Offer {
                out.push(kex(
                    channel_id,
                    peer,
                    KeyExchangeType::Answer,
                    KeyExchangePayload::Identity { token: my_identity_token.to_string() },
                ));
            }
            out.push(kex(channel_id, peer, KeyExchangeType::SenderKey, e2e.wrapped_own_key_for(peer)?));
        }
        KeyExchangePayload::SenderKey { wrapped } => {
            e2e.accept_sender_key(peer, &wrapped)?;
        }
    }
    Ok(out)
}

/// Paso 5: alguien salió del canal. Rota la clave y la reparte a los que quedan.
pub fn on_user_left(e2e: &mut E2eChannel, channel_id: ChannelId, peer: UserId) -> Vec<ClientMessage> {
    e2e.remove_peer_and_rotate(peer);
    e2e.peers()
        .into_iter()
        .filter_map(|p| {
            e2e.wrapped_own_key_for(p)
                .ok()
                .map(|w| kex(channel_id, p, KeyExchangeType::SenderKey, w))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_protocol::{
        auth::{sign_identity_token, signing_key_from_secret, IdentityClaims},
        e2e::E2eIdentity,
        voice::{VoiceFlags, VoiceHeader},
    };

    const SECRET: &str = "secreto-del-bff-de-pruebas-del-cliente-32";

    struct Peer {
        id: UserId,
        token: String,
        e2e: E2eChannel,
    }

    fn peer(channel: ChannelId) -> Peer {
        let id = UserId::new();
        let identity = E2eIdentity::generate();
        let key = signing_key_from_secret(SECRET).unwrap();
        let token = sign_identity_token(
            &key,
            &IdentityClaims { sub: id, username: "u".into(), e2e_pk: identity.public_key_b64(), iat: 0, exp: i64::MAX },
        );
        Peer { id, token, e2e: E2eChannel::new(identity, id, channel, key.verifying_key()) }
    }

    /// Simula al nodo: entrega cada mensaje a su destinatario con el emisor fijado.
    fn deliver(from: UserId, msgs: Vec<ClientMessage>) -> Vec<(UserId, KeyExchangeMessage)> {
        msgs.into_iter()
            .map(|m| match m {
                ClientMessage::KeyExchange(mut k) => {
                    k.sender_user_id = Some(from);
                    (k.target_user_id, k)
                }
                other => panic!("solo se esperan KeyExchange, llegó {other:?}"),
            })
            .collect()
    }

    /// Ejecuta mensajes hasta que no queden respuestas pendientes, en orden FIFO:
    /// el nodo reenvía por un único stream QUIC por destinatario, que entrega en
    /// orden (un `Answer` siempre llega antes que la `SenderKey` que le sigue).
    fn pump(peers: &mut [&mut Peer], channel: ChannelId, queue: Vec<(UserId, KeyExchangeMessage)>) {
        let mut queue: std::collections::VecDeque<_> = queue.into();
        while let Some((to, msg)) = queue.pop_front() {
            let p = peers.iter_mut().find(|p| p.id == to).expect("destinatario conocido");
            let replies = on_key_exchange(&mut p.e2e, channel, &p.token.clone(), &msg, 1).unwrap();
            queue.extend(deliver(p.id, replies));
        }
    }

    fn voice_header(sender: UserId, channel: ChannelId, seq: u32) -> VoiceHeader {
        VoiceHeader {
            version: 1,
            flags: VoiceFlags::empty().with_encrypted(),
            sequence: seq,
            timestamp_ms: 0,
            channel_id: channel,
            sender_id: sender,
        }
    }

    #[test]
    fn joiner_and_existing_member_end_up_with_each_others_keys() {
        let channel = ChannelId::new();
        let (mut a, mut b) = (peer(channel), peer(channel));
        // B se une con A ya presente: envía ofertas.
        let offers = deliver(b.id, offers_for(channel, &b.token, &[a.id]));
        pump(&mut [&mut a, &mut b], channel, offers);

        assert!(a.e2e.has_sender_key_from(b.id));
        assert!(b.e2e.has_sender_key_from(a.id));

        let h = voice_header(a.id, channel, 1);
        let sealed = a.e2e.seal(&h, b"opus").unwrap();
        assert_eq!(b.e2e.open(&h, &sealed).unwrap(), b"opus");
    }

    #[test]
    fn rotation_after_leave_excludes_the_leaver() {
        let channel = ChannelId::new();
        let (mut a, mut b, mut c) = (peer(channel), peer(channel), peer(channel));
        let o = deliver(b.id, offers_for(channel, &b.token, &[a.id]));
        pump(&mut [&mut a, &mut b, &mut c], channel, o);
        let o = deliver(c.id, offers_for(channel, &c.token, &[a.id, b.id]));
        pump(&mut [&mut a, &mut b, &mut c], channel, o);

        // C sale: A rota y reparte.
        let rotated = deliver(a.id, on_user_left(&mut a.e2e, channel, c.id));
        assert_eq!(rotated.len(), 1, "solo B recibe la nueva clave");
        pump(&mut [&mut a, &mut b, &mut c], channel, rotated);

        let h = voice_header(a.id, channel, 9);
        let sealed = a.e2e.seal(&h, b"secreto").unwrap();
        assert_eq!(b.e2e.open(&h, &sealed).unwrap(), b"secreto");
        assert!(c.e2e.open(&h, &sealed).is_err());
    }

    #[test]
    fn relay_without_sender_or_from_another_channel_is_rejected() {
        let channel = ChannelId::new();
        let (mut a, b) = (peer(channel), peer(channel));
        let ClientMessage::KeyExchange(mut k) = offers_for(channel, &b.token, &[a.id]).remove(0) else { panic!() };
        assert!(on_key_exchange(&mut a.e2e, channel, &a.token.clone(), &k, 1).is_err());
        k.sender_user_id = Some(b.id);
        k.channel_id = ChannelId::new();
        assert!(on_key_exchange(&mut a.e2e, channel, &a.token.clone(), &k, 1).is_err());
    }
}
