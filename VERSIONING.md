# Versionamiento

Este proyecto usa [Versionamiento Semántico](https://semver.org/lang/es/) con el formato `vX.Y.Z`.
Los servicios de Entropy viven en otro repositorio y tienen su propia versión.

- Qué cambió en cada versión: [CHANGELOG.md](CHANGELOG.md)
- Qué versiones funcionan juntas: [COMPATIBILITY.md](COMPATIBILITY.md)

## Regla principal

> **Cada push con funcionalidad debe incluir su entrada en `CHANGELOG.md`, en el mismo push.**

Aplica a cualquier rama, también a las que siguen en desarrollo. Un push de funcionalidad sin su entrada está incompleto y no se integra a `master`.

| El push contiene                                                 | ¿Entrada en el changelog?                   | ¿Revisar la matriz?                       |
| ---------------------------------------------------------------- | ------------------------------------------- | ----------------------------------------- |
| Funcionalidad nueva o cambio de comportamiento                   | Sí                                          | Sí                                        |
| Corrección de un error o de seguridad                            | Sí                                          | Si afecta la comunicación entre proyectos |
| Cambio de contrato (ver abajo)                                   | Sí, marcado **Incompatible** si corresponde | Siempre, en los dos repositorios          |
| Solo documentación, formato, tests o refactor sin efecto visible | Opcional                                    | No                                        |

## Qué número sube

| Parte         | Sube cuando                                                                               | Ejemplos                                                                             |
| ------------- | ----------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| **X — major** | Hay un cambio incompatible: algo que funcionaba con la versión anterior deja de funcionar | Dejar de funcionar con una versión del servidor que antes servía; quitar una función |
| **Y — minor** | Se agrega funcionalidad y lo anterior sigue funcionando                                   | Una pantalla o un control nuevo; aceptar una versión más del servidor                |
| **Z — patch** | Se corrige un error sin cambiar el contrato ni agregar funcionalidad                      | Corregir un botón; evitar una caída; ajustar un texto                                |

Al subir un número, los de su derecha vuelven a cero: `v1.4.2` → `v1.5.0` → `v2.0.0`. Si un cambio entra en varias categorías, manda la mayor.

### Versiones anteriores a `v1.0.0`

Las versiones `v0.Y.Z` son la etapa de desarrollo inicial. En ellas un cambio incompatible subía **Y**, con la marca **Incompatible**, así que dos versiones con distinto `Y` solo son compatibles si la matriz lo dice.

`v1.0.0` es la primera versión estable, con el protocolo 1.0. **Desde ella se aplica la tabla anterior sin excepciones:** todo cambio incompatible sube el major. Queda publicada cuando termina su validación y se crea el tag.

## Qué es el contrato

Para el cliente, el contrato es lo que necesita del servidor para funcionar:

- la API HTTP del BFF (cuentas y lista de servidores);
- los mensajes de señalización, el formato de los paquetes de voz y el cifrado, que toma del crate `entropy-protocol`.

El cliente compila contra `entropy-protocol` por ruta relativa. **La versión del servidor que esté en la carpeta hermana al compilar define con qué servidor funciona el resultado.**

La versión del protocolo (`PROTOCOL_VERSION` en `entropy-protocol`) es **otro número**: describe el contrato, no el producto. Una versión nueva del producto puede mantener el mismo protocolo. Un cambio incompatible del protocolo siempre obliga a un cambio incompatible de versión en los dos proyectos.

## Cómo trabajar

### En cada push de funcionalidad

1. Agregar la entrada en `CHANGELOG.md`. Si la rama es la de una versión que ya tiene sección propia y no está publicada, va en esa sección. En cualquier otro caso, va en `[Sin publicar]`.
2. Usar la categoría que corresponda: `Agregado`, `Cambiado`, `Corregido`, `Eliminado` o `Seguridad`.
3. Escribir qué cambia para quien usa o despliega el proyecto, no cómo se implementó.
4. Si cambia el contrato, marcar **Incompatible** cuando corresponda y actualizar `COMPATIBILITY.md` en los dos repositorios.

### Control automático

En cada pull request, el workflow `changelog` falla si hay cambios de funcionalidad y `CHANGELOG.md` no tiene líneas nuevas.

- No cuentan como funcionalidad, y son los únicos exentos:
  - documentación: `*.md`, `docs/`, `openspec/`, `odd/`;
  - pruebas en archivos separados: `*.test.js`, `tests.rs` y carpetas `tests/`, dentro de otra carpeta;
  - herramientas: `.github/`, `.atl/`, `.vite-hooks/`, `.gitignore`, `scripts/check-changelog.sh` y su prueba.
- La lista está en `scripts/check-changelog.sh`. Si cambia, actualizar también esta sección y `scripts/check-changelog.test.sh`.
- Si el cambio toca código pero no lo que hace (formato, tests dentro del mismo archivo, refactor), agregar la etiqueta **`sin-changelog`** al pull request.
- Para comprobarlo antes de subir: `scripts/check-changelog.sh origin/master`.

El control no cubre los push directos a `master`: ahí la regla depende de quien sube.

### Al publicar una versión

1. Elegir el número con la tabla de arriba, según el mayor cambio acumulado.
2. Pasar las entradas a una sección `[vX.Y.Z] - AAAA-MM-DD`.
3. Actualizar el número, sin la `v`, en `package.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock` y `src-tauri/tauri.conf.json`.
4. Completar la fila de la versión en `COMPATIBILITY.md` con lo que se probó.
5. Integrar a `master` y crear el tag anotado sobre ese commit: `git tag -a vX.Y.Z -m "vX.Y.Z"`.

Una versión publicada no se modifica: si algo falla, se publica otro patch.

## Estado inicial

Las versiones anteriores a este documento se asignaron de forma retroactiva a partir del historial. No tienen tag, y los archivos del proyecto todavía declaran `0.1.0` (`0.0.0` en `package.json`). El primer número que debe coincidir en todos lados es el de la próxima versión que se publique.
