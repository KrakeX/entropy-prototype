# Changelog

Registro de los cambios de este proyecto. Sigue el formato de [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/) y las reglas de [VERSIONING.md](VERSIONING.md).

**Cada push con funcionalidad agrega aquí su entrada, en el mismo push.** Las versiones que funcionan juntas están en [COMPATIBILITY.md](COMPATIBILITY.md).

## [Sin publicar]

## [v0.2.1-beta.1] - 2026-12-28

Versión de prueba de los instaladores. Tiene las mismas funciones y la misma compatibilidad que la v0.2.0.

### Agregado

- Lineamientos de versionamiento, matriz de compatibilidad y este changelog.
- Control automático en cada pull request: falla si hay funcionalidad nueva sin su entrada en el changelog.
- Instaladores para Windows y macOS en GitHub Releases, generados al subir un tag.

### Corregido

- La aplicación empaquetada incluye sus iconos y carga la interfaz desde su propia ruta, no la de GitHub Pages.
- En macOS, la aplicación empaquetada puede pedir permiso para usar el micrófono.

## [v1.0.0] - En validación

Rama `feat/voice-hardening`. Requiere el servidor v1.0.0.

### Agregado

- Controles de voz conectados: silenciar el micrófono, silenciar el audio y salir del canal.
- Volver atrás desde un servidor desconecta del nodo.
- Revisiones y tests automáticos en cada pull request.

### Cambiado

- **Incompatible:** usa la versión 1.0 del protocolo. No funciona con servidores anteriores a v1.0.0.
- El indicador de conexión muestra el estado real.
- Iniciar sesión de nuevo cierra la conexión y la voz anteriores.

### Corregido

- Cambiar de canal cierra por completo la sesión de voz anterior.
- Si el nodo se desconecta, la voz y la pantalla vuelven a su estado inicial.
- Una respuesta tardía del nodo ya no muestra como unido un canal al que no se entró.

### Seguridad

- Mejoras en el cifrado de voz, en el manejo de credenciales y en la validación de paquetes.

## [v0.4.0] - En desarrollo

Rama `feat/enforce-encrypted-transport`.

### Agregado

- Campo opcional para la huella del certificado al conectarse a un servidor privado.

### Cambiado

- Las compilaciones de producción solo aceptan `https://` para el servidor de cuentas y comprueban el certificado del nodo. Las de desarrollo aceptan `http://` solo hacia el mismo equipo.
- El proyecto usa Vite+ para compilar, revisar y probar.

### Corregido

- Una huella vacía se trata como ausente.

## [v0.3.0] - 2026-12-13

Rama `feat/e2e-auth-client`. Requiere el servidor v0.3.0 o v0.4.0.

### Agregado

- Registro e inicio de sesión.
- Voz cifrada de extremo a extremo.

### Cambiado

- **Incompatible:** hace falta una cuenta para conectarse. No funciona con servidores anteriores a v0.3.0.

### Corregido

- La lista de servidores se pide al mismo servidor donde se inició sesión.

## [v0.2.0] - 2026-09-15

### Agregado

- Captura y reproducción de audio con el códec Opus.
- Ingreso a canales de voz por nombre.

Entrar a voz requiere la rama `feat/voice-mvp-e2e` del servidor, integrada después en su v0.3.0.

## [v0.1.0] - 2026-04-14

### Agregado

- Prototipo de la interfaz.
- Aplicación de escritorio con Tauri: lista de servidores y conexión a un nodo.

---

Las versiones v0.1.0 a v1.0.0 se asignaron de forma retroactiva y todavía no tienen tag. La fecha es la del último cambio de código de cada una; las que no están publicadas pueden cambiar.
