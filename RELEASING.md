# Publicar una versión

Subir un tag `vX.Y.Z` compila los instaladores de Windows y macOS y crea la versión en [GitHub Releases](https://github.com/KrakeX/entropy-prototype/releases). El número se elige con [VERSIONING.md](VERSIONING.md).

## Pasos

1. Completar los pasos de "Al publicar una versión" de [VERSIONING.md](VERSIONING.md), hasta integrar en `master`.
2. Comprobar antes de crear el tag: `scripts/check-release.sh v1.0.0-beta.1`
3. Crear y subir el tag:

   ```bash
   git tag -a v1.0.0-beta.1 -m "v1.0.0-beta.1"
   git push origin v1.0.0-beta.1
   ```

4. Si es una versión productiva, probar los instaladores del borrador y publicarlo desde GitHub.

## Prueba o producción

| | Prueba: `v1.0.0-beta.1` (también `alpha` y `rc`) | Producción: `v1.0.0` |
|---|---|---|
| Firma | Sin certificados. El sistema muestra un aviso al abrirla | **Obligatoria.** Sin certificados, el pipeline falla |
| Resultado | Pre-release publicada | Borrador para revisar y publicar |
| Notas | Su propia sección del changelog o, si no tiene, la de `v1.0.0` | La sección `[v1.0.0] - AAAA-MM-DD` |

El pipeline también falla si el commit no está en `master` o si algún archivo declara otra versión.

## Versión del servidor

`.server-ref` guarda el commit exacto de `entropy-architecture` contra el que se compila. Al cambiar de protocolo hay que actualizarlo en el mismo cambio. El commit debe estar subido y seguir en alguna rama o tag de ese repositorio.

## Acceso al repositorio del servidor

El repositorio es privado y se lee con una clave SSH de solo lectura, que no da acceso a ningún otro. Está en el entorno `release` de GitHub como `SERVER_DEPLOY_KEY`, y solo la reciben los tags `v*`. Para crearla o reemplazarla:

```bash
scripts/rotate-server-deploy-key.sh
```

## Certificados de producción

**macOS.** Hace falta una cuenta Apple Developer y un certificado *Developer ID Application*. Estos valores se cargan en el entorno `release`:

| Secret | Contenido |
|---|---|
| `APPLE_CERTIFICATE` | El `.p12` en base64 |
| `APPLE_CERTIFICATE_PASSWORD` | La contraseña del `.p12` |
| `APPLE_SIGNING_IDENTITY` | `Developer ID Application: Nombre (EQUIPO)` |
| `APPLE_ID` | El correo de la cuenta |
| `APPLE_PASSWORD` | Una contraseña específica de app |
| `APPLE_TEAM_ID` | El identificador del equipo |

Cada uno se carga con `gh secret set NOMBRE --env release`, que pide el valor sin mostrarlo.

**Windows.** Falta elegir el servicio de firma. Una vez elegido, se configura en `bundle.windows.signCommand` de `src-tauri/tauri.conf.json`, y el paso "Build (Windows)" de `release.yml` recibe sus credenciales. El pipeline comprueba que el instalador tenga una firma válida.
