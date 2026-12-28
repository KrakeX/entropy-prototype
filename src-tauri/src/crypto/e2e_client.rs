//! Reacciones del cliente a los eventos del canal para mantener las claves E2E.
//!
//! Todas las funciones son puras: reciben el estado E2E del canal y devuelven la
//! lista de `ClientMessage` que hay que escribir en el stream QUIC. Así se prueban
//! sin red, y la escritura queda en un solo lugar (`commands`).
//!
//! Flujo (ver `entropy_protocol::e2e`):
//! 1. Al unirme, envío `Offer` con mi token de identidad (nunca el de sesión) y el
//!    nonce de esta unión a cada participante existente. Cada unión es un
//!    `E2eChannel` nuevo: lo de una unión anterior no se puede reusar.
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

fn kex(channel_id: ChannelId, target: UserId, exchange_type: KeyExchangeType, payload: String) -> ClientMessage {
    ClientMessage::KeyExchange(KeyExchangeMessage {
        target_user_id: target,
        // Lo completa el nodo con la identidad autenticada; enviarlo no tiene efecto.
        sender_user_id: None,
        channel_id,
        exchange_type,
        payload,
    })
}

/// Paso 1: ofertas para los participantes que ya estaban en el canal.
///
/// Las arma `e2e`, el estado de ESTA unión: el payload lleva su nonce, así que las
/// claves de par (y todo lo que se envuelva con ellas) quedan atadas a esta unión.
pub fn offers_for(e2e: &E2eChannel, my_identity_token: &str, peers: &[UserId]) -> Vec<ClientMessage> {
    let channel_id = e2e.channel_id();
    let payload = e2e.identity_payload(my_identity_token);
    peers
        .iter()
        .map(|&peer| kex(channel_id, peer, KeyExchangeType::Offer, payload.clone()))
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
        KeyExchangePayload::Identity { token, nonce } => {
            e2e.accept_peer_token(peer, &token, nonce, now)?;
            if msg.exchange_type == KeyExchangeType::Offer {
                out.push(kex(channel_id, peer, KeyExchangeType::Answer, e2e.identity_payload(my_identity_token)));
            }
            out.push(kex(channel_id, peer, KeyExchangeType::SenderKey, e2e.wrapped_own_key_for_join(peer, nonce)?.encode()));
        }
        KeyExchangePayload::SenderKey { wrapped } => {
            e2e.accept_sender_key(peer, &wrapped)?;
        }
    }
    Ok(out)
}

/// Paso 5: alguien salió del canal. Rota la clave y la reparte a los que quedan,
/// envuelta para cada unión conocida de cada uno: si un par se reconectó, no hace
/// falta adivinar cuál es la vigente (ignora las que ya no son suyas).
pub fn on_user_left(e2e: &mut E2eChannel, channel_id: ChannelId, peer: UserId) -> Vec<ClientMessage> {
    e2e.remove_peer_and_rotate(peer);
    e2e.peers()
        .into_iter()
        .flat_map(|p| {
            e2e.wrapped_own_keys_for(p)
                .unwrap_or_default()
                .into_iter()
                .map(move |w| kex(channel_id, p, KeyExchangeType::SenderKey, w.encode()))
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
        identity: E2eIdentity,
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
        let e2e = E2eChannel::new(identity.clone(), id, channel, key.verifying_key());
        Peer { id, token, identity, e2e }
    }

    impl Peer {
        /// The same user (same login session) joining the channel again: as in
        /// `join_voice_channel`, a new join is a new `E2eChannel`.
        fn rejoin(&self) -> Peer {
            let key = signing_key_from_secret(SECRET).unwrap();
            let e2e = E2eChannel::new(self.identity.clone(), self.id, self.e2e.channel_id(), key.verifying_key());
            Peer { id: self.id, token: self.token.clone(), identity: self.identity.clone(), e2e }
        }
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
    ///
    /// Devuelve todo lo que el nodo reenvió, como lo grabaría un nodo malicioso.
    fn pump(
        peers: &mut [&mut Peer],
        channel: ChannelId,
        queue: Vec<(UserId, KeyExchangeMessage)>,
    ) -> Vec<(UserId, KeyExchangeMessage)> {
        let mut recorded = Vec::new();
        let mut queue: std::collections::VecDeque<_> = queue.into();
        while let Some((to, msg)) = queue.pop_front() {
            recorded.push((to, msg.clone()));
            let p = peers.iter_mut().find(|p| p.id == to).expect("destinatario conocido");
            let replies = on_key_exchange(&mut p.e2e, channel, &p.token.clone(), &msg, 1).unwrap();
            queue.extend(deliver(p.id, replies));
        }
        recorded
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
        let offers = deliver(b.id, offers_for(&b.e2e, &b.token, &[a.id]));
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
        let o = deliver(b.id, offers_for(&b.e2e, &b.token, &[a.id]));
        pump(&mut [&mut a, &mut b, &mut c], channel, o);
        let o = deliver(c.id, offers_for(&c.e2e, &c.token, &[a.id, b.id]));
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
        let ClientMessage::KeyExchange(mut k) = offers_for(&b.e2e, &b.token, &[a.id]).remove(0) else { panic!() };
        assert!(on_key_exchange(&mut a.e2e, channel, &a.token.clone(), &k, 1).is_err());
        k.sender_user_id = Some(b.id);
        k.channel_id = ChannelId::new();
        assert!(on_key_exchange(&mut a.e2e, channel, &a.token.clone(), &k, 1).is_err());
    }

    fn is_sender_key(msg: &KeyExchangeMessage) -> bool {
        matches!(KeyExchangePayload::decode(&msg.payload), Ok(KeyExchangePayload::SenderKey { .. }))
    }

    /// T8/S8 (F1): after a member leaves and joins the same channel again, the
    /// wrapped keys and voice packets the node recorded before do not open on
    /// either side, and both hear each other again.
    #[test]
    fn after_a_rejoin_what_the_node_recorded_before_does_not_open_and_both_hear_each_other() {
        let channel = ChannelId::new();
        let (mut a, mut b) = (peer(channel), peer(channel));
        let offers = deliver(b.id, offers_for(&b.e2e, &b.token, &[a.id]));
        let recorded = pump(&mut [&mut a, &mut b], channel, offers);
        let old_a_identity: Vec<_> =
            recorded.iter().filter(|(to, m)| *to == b.id && m.exchange_type == KeyExchangeType::Answer).cloned().collect();
        assert_eq!(old_a_identity.len(), 1, "A answered B's offer");
        let (h_a, h_b) = (voice_header(a.id, channel, 1), voice_header(b.id, channel, 1));
        let old_from_a = a.e2e.seal(&h_a, b"antes-a").unwrap();
        let old_from_b = b.e2e.seal(&h_b, b"antes-b").unwrap();
        assert_eq!(b.e2e.open(&h_a, &old_from_a).unwrap(), b"antes-a");
        assert_eq!(a.e2e.open(&h_b, &old_from_b).unwrap(), b"antes-b");

        // A leaves (B gets UserLeft and rotates) and joins again with a new E2eChannel.
        assert!(on_user_left(&mut b.e2e, channel, a.id).is_empty(), "nobody else to send the new key to");
        let mut a = a.rejoin();
        let offers = deliver(a.id, offers_for(&a.e2e, &a.token, &[b.id]));
        pump(&mut [&mut a, &mut b], channel, offers);

        // The node replays every wrapped key and A's old identity: none is accepted.
        let replays = recorded.iter().filter(|(_, m)| is_sender_key(m)).chain(&old_a_identity);
        let mut replayed = 0;
        for (to, msg) in replays {
            let p = if *to == a.id { &mut a } else { &mut b };
            let token = p.token.clone();
            assert!(on_key_exchange(&mut p.e2e, channel, &token, msg, 1).is_err(), "replayed {:?} accepted", msg.exchange_type);
            replayed += 1;
        }
        assert_eq!(replayed, 3, "two wrapped keys and one identity");
        // ...nor the voice packets recorded before the rejoin.
        assert!(b.e2e.open(&h_a, &old_from_a).is_err(), "A's packet from the previous join");
        assert!(a.e2e.open(&h_b, &old_from_b).is_err(), "B's packet from before A's rejoin");

        // Both hear each other again.
        let new_from_a = a.e2e.seal(&h_a, b"ahora-a").unwrap();
        assert_eq!(b.e2e.open(&h_a, &new_from_a).unwrap(), b"ahora-a");
        let h_b2 = voice_header(b.id, channel, 2);
        let new_from_b = b.e2e.seal(&h_b2, b"ahora-b").unwrap();
        assert_eq!(a.e2e.open(&h_b2, &new_from_b).unwrap(), b"ahora-b");
    }

    /// T8/S8 (F2): a peer whose connection dropped after several rotations
    /// joins again at epoch 1 without the others seeing `UserLeft`, and is heard.
    #[test]
    fn a_peer_that_reconnects_without_user_left_after_several_rotations_is_heard() {
        let channel = ChannelId::new();
        let (mut a, mut b) = (peer(channel), peer(channel));
        let offers = deliver(b.id, offers_for(&b.e2e, &b.token, &[a.id]));
        pump(&mut [&mut a, &mut b], channel, offers);
        // Other members leave three times: B rotates each time and sends A its new key.
        for _ in 0..3 {
            let rotated = deliver(b.id, on_user_left(&mut b.e2e, channel, UserId::new()));
            assert_eq!(rotated.len(), 1);
            pump(&mut [&mut a, &mut b], channel, rotated);
        }
        assert_eq!(b.e2e.own_epoch(), 4);
        let h = voice_header(b.id, channel, 1);
        let before = b.e2e.seal(&h, b"antes").unwrap();
        assert_eq!(a.e2e.open(&h, &before).unwrap(), b"antes");

        // B reconnects and joins again; A never got a UserLeft.
        let mut b = b.rejoin();
        assert_eq!(b.e2e.own_epoch(), 1, "a new join starts at epoch 1");
        let offers = deliver(b.id, offers_for(&b.e2e, &b.token, &[a.id]));
        pump(&mut [&mut a, &mut b], channel, offers);

        let h2 = voice_header(b.id, channel, 2);
        let after = b.e2e.seal(&h2, b"despues").unwrap();
        assert_eq!(a.e2e.open(&h2, &after).unwrap(), b"despues", "A hears B's new join");
        let ha = voice_header(a.id, channel, 1);
        let from_a = a.e2e.seal(&ha, b"hola").unwrap();
        assert_eq!(b.e2e.open(&ha, &from_a).unwrap(), b"hola", "B hears A");
        assert!(a.e2e.open(&h, &before).is_err(), "B's packet from the previous join does not open again");
    }

    /// N1: B reconnects while its previous connection was still answering A's
    /// Offer, and the node relays that old Answer and key after the new Offer.
    /// Both must hear each other, also after a rotation of either side.
    #[test]
    fn a_late_answer_from_the_previous_connection_does_not_silence_the_new_one() {
        fn hear(from: &mut Peer, to: &mut Peer, channel: ChannelId, seq: u32) {
            let h = voice_header(from.id, channel, seq);
            let sealed = from.e2e.seal(&h, b"voz").unwrap();
            assert_eq!(to.e2e.open(&h, &sealed).unwrap(), b"voz");
        }
        // Like the receive loop: a message meant for an older join is refused and logged.
        fn relay(peers: &mut [&mut Peer], channel: ChannelId, msgs: Vec<(UserId, KeyExchangeMessage)>) {
            let mut queue: std::collections::VecDeque<_> = msgs.into();
            while let Some((to, msg)) = queue.pop_front() {
                let p = peers.iter_mut().find(|p| p.id == to).unwrap();
                let token = p.token.clone();
                if let Ok(replies) = on_key_exchange(&mut p.e2e, channel, &token, &msg, 1) {
                    queue.extend(deliver(p.id, replies));
                }
            }
        }

        let channel = ChannelId::new();
        let (mut a, mut b1) = (peer(channel), peer(channel));
        let to_b1 = deliver(a.id, offers_for(&a.e2e, &a.token, &[b1.id])).remove(0).1;
        let token = b1.token.clone();
        let late = deliver(b1.id, on_key_exchange(&mut b1.e2e, channel, &token, &to_b1, 1).unwrap());

        let mut b2 = b1.rejoin();
        let mut msgs = deliver(b2.id, offers_for(&b2.e2e, &b2.token, &[a.id]));
        msgs.extend(late);
        relay(&mut [&mut a, &mut b2], channel, msgs);
        hear(&mut a, &mut b2, channel, 1);
        hear(&mut b2, &mut a, channel, 1);

        // Somebody else leaves: each side rotates and sends its new key.
        let rotated = deliver(a.id, on_user_left(&mut a.e2e, channel, UserId::new()));
        relay(&mut [&mut a, &mut b2], channel, rotated);
        let rotated = deliver(b2.id, on_user_left(&mut b2.e2e, channel, UserId::new()));
        relay(&mut [&mut a, &mut b2], channel, rotated);
        hear(&mut a, &mut b2, channel, 2);
        hear(&mut b2, &mut a, channel, 2);

        // The same with the late link first in A's list.
        let mut b3 = b2.rejoin();
        let offers = deliver(b3.id, offers_for(&b3.e2e, &b3.token, &[a.id]));
        relay(&mut [&mut a, &mut b3], channel, offers);
        let rotated = deliver(a.id, on_user_left(&mut a.e2e, channel, UserId::new()));
        relay(&mut [&mut a, &mut b3], channel, rotated);
        hear(&mut a, &mut b3, channel, 3);
    }
}
