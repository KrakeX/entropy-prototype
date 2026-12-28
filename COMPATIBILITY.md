# Compatibilidad

Qué versiones del cliente de escritorio y de los servicios de Entropy funcionan juntas.

## Versiones del cliente

| Versión | Estado                          | Dónde está                         |
| ------- | ------------------------------- | ---------------------------------- |
| v0.1.0  | Reemplazada                     | `master` hasta `1341b2d`           |
| v0.2.0  | Integrada                       | `master` en `74c9123`              |
| v0.3.0  | En rama, publicada en el remoto | `feat/e2e-auth-client`             |
| v0.4.0  | En desarrollo                   | `feat/enforce-encrypted-transport` |
| v1.0.0  | En validación                   | `feat/voice-hardening`             |

## Cliente y servidor

Estados: ✅ funciona · ⚠️ funciona en parte · ❌ no funciona

| Cliente ↓ / Servidor → | v0.1.0 | v0.2.0 | v0.3.0 | v0.4.0 | v1.0.0 |
| ---------------------- | ------ | ------ | ------ | ------ | ------ |
| **v0.1.0**             | ⚠️ (1) | ⚠️ (1) | ❌ (3) | ❌ (3) | ❌ (3) |
| **v0.2.0**             | ⚠️ (2) | ⚠️ (2) | ❌ (3) | ❌ (3) | ❌ (3) |
| **v0.3.0**             | ❌ (4) | ❌ (4) | ✅     | ✅ (5) | ❌ (6) |
| **v0.4.0**             | ❌ (4) | ❌ (4) | ⚠️ (7) | ✅     | ❌ (6) |
| **v1.0.0**             | ❌ (4) | ❌ (4) | ❌ (6) | ❌ (6) | ✅     |

1. Lista servidores y se conecta al nodo. Estas versiones no tienen voz.
2. Lista servidores y se conecta, pero no entra a canales de voz: el servidor no responde al ingreso. La voz del cliente v0.2.0 se desarrolló contra la rama `feat/voice-mvp-e2e` del servidor, que se integró en la v0.3.0.
3. El nodo rechaza la conexión: desde el servidor v0.3.0 hace falta una cuenta y una sesión válida.
4. El inicio de sesión falla: el servidor todavía no tiene cuentas reales.
5. Funciona, sin comprobar el certificado del nodo (eso llega con el cliente v0.4.0).
6. El inicio de sesión falla: cambió el formato de las credenciales entre v0.4.0 y v1.0.0.
7. Solo en compilaciones de desarrollo. Las de producción no se conectan, porque ese servidor no publica la huella del certificado.

**Recomendación:** usar v1.0.0 en los dos proyectos cuando esté publicada. Es la única combinación con todas las funciones.

### Cómo se comprobó

| Combinación       | Evidencia                                                                                                                  |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------- |
| v1.0.0 con v1.0.0 | Pruebas automáticas de ambos proyectos y dos clientes contra un nodo real, sin micrófono. Falta la prueba manual con audio |
| Todas las demás   | Comparación del código de ambos lados. No se ejecutaron juntas                                                             |

## Versión del protocolo

| `PROTOCOL_VERSION` | Servidor        | Cliente         |
| ------------------ | --------------- | --------------- |
| 0.1                | v0.1.0 a v0.4.0 | v0.1.0 a v0.4.0 |
| 1.0                | v1.0.0          | v1.0.0          |

El protocolo 0.1 cubre versiones incompatibles entre sí, porque el número no se actualizó cuando correspondía. **Para esas versiones, vale la matriz y no el número del protocolo.** Desde 1.0, todo cambio incompatible debe subirlo.

## Cómo mantener esta matriz

- Esta tabla está en los dos repositorios. Un cambio de contrato la actualiza en **ambos**, en el mismo trabajo.
- Cada versión nueva agrega su fila o columna. Las combinaciones no probadas se marcan como tales en "Cómo se comprobó"; no se dan por buenas.
- Las reglas para elegir el número están en [VERSIONING.md](VERSIONING.md).
