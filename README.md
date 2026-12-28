# ENTROPY — Secure Communication Platform

Cliente de escritorio para una plataforma de comunicación en tiempo real para eSports, con enfoque **privacy-first** y arquitectura federada.

> Proyecto académico — Taller de Innovación y Emprendimiento, Solemne 1
> Universidad San Sebastián, Chile — 2026

---

## Stack

### Frontend

- **Framework:** Svelte 5
- **Build tool:** Vite 8
- **Diseño:** Google Stitch (design system propio)
- **Fuentes:** Space Grotesk · Manrope · JetBrains Mono
- **Iconos:** Material Symbols

### Desktop (Tauri v2)

- **Runtime:** Tauri 2 — envuelve el frontend Svelte en una ventana nativa
- **Backend:** Rust (tokio, async)
- **Audio:** cpal (captura/playback cross-platform) + Opus (codec)
- **Red:** UDP (voz) + QUIC via quinn (señalización/texto). Antes de enviar voz, el cliente enlaza su dirección UDP con el nodo mediante un reto-respuesta con la clave de cada unión al canal (`entropy_protocol::voice_bind`) y lo repite cada 5 s, lo que también mantiene abierto el NAT
- **Anti-repetición:** cada paquete de voz se acepta una sola vez (ventana deslizante de `E2eChannel::open`). Cada unión a un canal es un `E2eChannel` nuevo con su propio nonce, que viaja en el `Offer`/`Answer`: las claves y paquetes de una unión anterior no se abren en la siguiente
- **Cifrado:** X25519 ECDH (key exchange) + AES-256-GCM (voz y mensajes)

---

## Estructura del proyecto

```
src/                          # Frontend Svelte
├── features/                 # Screaming architecture por dominio
│   ├── welcome/
│   ├── servers/
│   ├── channels/
│   └── competition/
├── components/               # UI compartida cross-feature
├── stores/                   # Estado global (Svelte 5 $state)
├── data/                     # Mock data
├── utils/                    # Helpers
└── styles/                   # Design tokens CSS

src-tauri/                    # Backend Rust
├── src/
│   ├── commands/             # Comandos invocables desde Svelte
│   ├── voice/                # Captura, playback, codec, UDP, mezcla
│   ├── signaling/            # QUIC client + handler de mensajes
│   └── crypto/               # Key exchange, cifrado, descifrado
└── tauri.conf.json
```

---

## Instalación

### Prerequisitos

- Node.js + pnpm
- Rust + Cargo

```bash
pnpm install
```

### Desarrollo web (solo frontend)

```bash
pnpm dev
```

### Desarrollo desktop (Tauri)

```bash
pnpm tauri dev
```

### Build web (GitHub Pages)

```bash
pnpm build
# Output en docs/ (configurado para GitHub Pages)
```

### Build desktop

```bash
pnpm tauri build
```

---

## Pantallas implementadas

| Pantalla            | Descripción                                                    |
| ------------------- | -------------------------------------------------------------- |
| Welcome             | Vista de bienvenida con grid de features y lista de servidores |
| Red Pública         | Explorador de nodos geográficos con indicadores de latencia    |
| Servidor Privado    | Formulario de conexión directa por IP:puerto                   |
| Canal — Normal      | Vista de canales de texto y voz con chat                       |
| Canal — Competición | Modo de bajo consumo con grid de voz y métricas tácticas       |

---

## Propuesta de valor

1. **Cifrado E2E** — X25519 ECDH + AES-256-GCM. El servidor nunca ve el contenido en claro. Sin biometría ni documentos de identidad.
2. **Arquitectura federada** — Servidores públicos + self-hosted + conexión directa por IP:puerto.
3. **Modo Competición** — Recursos reducidos, notificaciones silenciadas, métricas de red en tiempo real.

---

## Versiones y cambios

| Documento                            | Para qué sirve                                            |
| ------------------------------------ | --------------------------------------------------------- |
| [CHANGELOG.md](CHANGELOG.md)         | Qué cambió en cada versión                                |
| [COMPATIBILITY.md](COMPATIBILITY.md) | Qué versiones del cliente y del servidor funcionan juntas |
| [VERSIONING.md](VERSIONING.md)       | Cómo se numeran las versiones (`vX.Y.Z`)                  |

Cada push con funcionalidad debe agregar su entrada en `CHANGELOG.md`.

---

## Autores

Pablo Durán Celis
