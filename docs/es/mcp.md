# El protocolo a nivel de objeto

`midori-mcp` es un conjunto cerrado de verbos sobre un documento de escena. Dice
qué cambiar, no qué renderizar: un verbo nombra un objeto, una clave o un eje, y
la respuesta nombra el objeto, la revisión y la huella. Nada aquí sabe de
fotogramas, ventanas, sesiones ni apretones de manos, y por eso la revisión del
protocolo puede moverse sin tocar los verbos y por eso un anfitrión puede
servirlos por cualquier canal.

El único sitio que sabe qué tiene que llevar una petición es `wire`: un mensaje
JSON-RPC por línea a la entrada, las líneas que hay que escribir a la salida. No
hace E/S por su cuenta, así que cada regla de allí se prueba sin un proceso.

## La revisión

```rust
pub const PROTOCOL_REVISION: &str = "2026-07-28";
```

Esa línea en `packages/midori-mcp/src/lib.rs` es la única fuente de verdad del
protocolo: pasar a una revisión más nueva es un cambio en ella y una
comprobación de qué dice el registro de cambios que se movió. Los arneses de
prueba bajo `tools/` y las especificaciones de sesión bajo `scenes/mcp/` llevan
la misma fecha en sus propias constantes, porque hablan con el servidor desde
fuera de él.

`2026-07-28` hizo el protocolo sin estado. No hay apretón de manos `initialize`:
cada petición lleva su versión de protocolo y las capacidades del cliente en
`_meta`, un servidor responde `server/discover`, y cada resultado dice qué es
con `resultType`. `ping` y las sesiones de protocolo ya no están.

El servidor es, aun así, de dos eras. Un cliente que abre con `initialize` queda
en la semántica antigua, basada en apretón de manos, mientras dure la conexión;
las revisiones que acepta así son `2025-11-25`, `2025-06-18`, `2025-03-26` y
`2024-11-05`. Una petición que lleva el `_meta` por petición se sirve sin
estado.

## Qué tiene que llevar una petición

En la semántica sin estado, el `params._meta` de cada petición tiene que
contener:

- `io.modelcontextprotocol/protocolVersion`, la revisión que habla quien llama;
- `io.modelcontextprotocol/clientCapabilities`, un objeto, posiblemente vacío.

Una petición a la que le falta cualquiera de los dos se rechaza con `-32602`.
Una revisión que este servidor no habla se rechaza con `-32022`, y la respuesta
nombra las que sí habla. `server/discover` informa de `supportedVersions`, las
capacidades (`{"tools": {}}`) e instrucciones para un modelo. `tools/list`
responde las once herramientas con `ttlMs` y `cacheScope` en la parte superior
del resultado, no en `_meta`.

Un resultado es `structuredContent` — el JSON propio del verbo — más ese mismo
JSON como un único bloque de texto para los clientes que solo leen texto. Un
verbo que rechaza es un *resultado* con `isError: true`, porque un rechazo es
cosa que el modelo debe corregir, no cosa que el transporte deba abandonar.

## Los once verbos

| Verbo | Intención | Rechaza |
| --- | --- | --- |
| `scene.describe` | Id, revisión, huella, modo de cámara, número de objetos y las cámaras que nombra. | Nada; solo lee. |
| `object.get` | Un objeto por id: clase, transformación, config. | Un id que ningún objeto tiene. |
| `object.query` | Objetos por id, por clase y un campo de config; 50 por defecto. | Un id que ningún objeto tiene. |
| `scene.diff` | Qué cambió entre dos revisiones. | Una revisión que no está en el historial. |
| `object.spawn` | Un objeto nuevo: clase, config, posición. | Una revisión obsoleta, un id ya usado, una escritura rechazada. |
| `object.update` | Claves de config existentes, o ejes. | Una revisión obsoleta, una clave que no tiene, una operación nula. |
| `scene.validate` | El documento comprobado, plugins incluidos. | Nada; solo informa. |
| `object.destroy` | Un objeto, con su subárbol. | Una revisión obsoleta, un id ausente, ninguna confirmación. |
| `scene.transaction` | Varias operaciones, todas o ninguna. | Una revisión obsoleta, más de 20 operaciones, una operación nula. |
| `scene.history` | `list`, `undo` o `redo`. | Un paso más allá de cualquiera de los dos extremos del historial. |
| `scene.shot` | Una imagen de la escena tal como está: su huella y el archivo; en línea a petición. | Una cámara que la escena no nombra, una huella que ya pasó, un nombre que no es un `.png` junto a la escena, o falta de renderizador acoplado. |

`binding.attach` no está entre ellos. Necesita una fuente de datos a la que
conectarse, y el motor todavía no tiene ninguna, así que el décimo verbo es
`scene.validate` en lugar de un verbo que no hace nada.

## Tomar una imagen

`scene.shot` fotografía la escena tal como está y no consume ninguna revisión:
la respuesta lleva la huella de la imagen (`sha256:` de los propios bytes del
PNG — dos motores que coinciden en el documento pueden no coincidir en el
píxel), la revisión y la huella del documento que leyó, la cámara, el instante,
el tamaño y dónde está el archivo. Por omisión la imagen en sí queda fuera de
la respuesta — una sesión que lee una escena no necesita cada imagen de ella en
la transcripción — y `inline: true` la añade como `png_b64`.

`camera` nombra una entrada de `[[cameras]]`; sin ella se fotografía la cámara
de la ventana, al tamaño de la ventana. `at` fija el reloj de la escena, en
segundos, exactamente como lo hace `midori render --at`: en la misma máquina,
la misma cámara en el mismo instante da la misma huella, haga lo que haga el
renderizador por lo demás. `expect_digest` rechaza la toma cuando el documento
ya no es el que leyó quien llama. `out_path` nombra el archivo, un único `.png`
junto a la escena; sin nombre, la imagen se nombra a sí misma `shot-<at>.png`,
así que dos tomas de un mismo instante caen en un mismo archivo.

Una toma necesita un renderizador. Este crate trabaja solo sobre documentos:
quien abre la escena acopla uno — el binario detrás de `midori run --serve-mcp`
fotografía con su propio carril `midori render --at`, lanzado como proceso hijo
sobre una copia del documento escrita junto a la escena. Sin él, el verbo
rechaza en lugar de fingir.

## Confirmación

`object.destroy` no se puede deshacer reproduciendo un documento, así que
necesita que una persona esté de acuerdo. En la semántica sin estado ese es el
flujo de dos pasos del propio protocolo: a una primera llamada se le responde
con `resultType: "input_required"` y un `inputRequests.confirm` que describe una
`elicitation/create` con un esquema de sí o no, más un `requestState` firmado;
el cliente reintenta la misma llamada con la respuesta en
`inputResponses.confirm` y el `requestState` que se le dio.

Lo que quien llama haya escrito bajo `confirm_token` se elimina antes de que el
verbo lo vea, y el esquema publicado de `object.destroy` no tiene ese campo: una
cadena que cualquiera puede escribir no es una persona que acepta. El
`requestState` es un HMAC sobre la petición para la que se emitió y caduca a los
300 segundos, así que una respuesta dada para un objeto no se puede reutilizar
para otro. Si el cliente no ha dicho que puede plantear una pregunta al usuario,
la llamada se rechaza en lugar de ejecutarse.

En la semántica antigua el servidor emite la pregunta él mismo como una petición
en el mismo flujo y termina la llamada cuando llega la respuesta.

## Revisiones, historial y deshacer

Una escena se abre en la revisión 1. Cada escritura aceptada produce exactamente
una revisión: una transacción con cinco operaciones es una revisión, y un
rechazo no consume ninguna — lo que a quien llama se le dice que cambió es
exactamente lo que reproduce una repetición.

Cada escritura nombra `expect_revision`. Una escritura que nombra cualquier otra
revisión se rechaza con la revisión en la que está la escena y no cambia nada,
así que dos escritores no pueden sobrescribirse en silencio. `scene.diff` lee
los documentos que guarda el historial por revisión, y el historial guarda uno
por revisión.

Un parche solo puede tocar lo que es pintable. `id`, `kind` y `children` son
estructura, y una clave de config que el objeto no tiene ya se rechaza, así que
la configuración de un plugin no se puede inventar desde fuera. Una escritura
tampoco puede dejar la escena con un problema que no tiene: los problemas del
documento después de la escritura se comparan con los admitidos antes de ella, y
por eso una escena con dos objetos rotos se puede reparar escritura a escritura.

`scene.history` mueve la posición de lectura una revisión cada vez. Deshacer
restaura el documento que tenía esa revisión, en lugar de invertir un diff;
rehacer camina de vuelta hacia delante. Una escritura después de un deshacer
empieza una línea nueva de historial en vez de resucitar la rama que se deshizo.

La huella de cada revisión es el SHA-256 del TOML del documento (`sha256`, el
`digest_algorithm` que informa `scene.describe`). Dos motores que coinciden en
el documento coinciden en la huella, sea lo que sea que dibujaron.

## Acoplar un transporte

Los verbos no dicen nada sobre cómo se llega a ellos. `wire::Server` lee una
línea, edita un `SceneState` y devuelve las líneas que hay que escribir —
`Outcome::Lines` o `Outcome::Quiet`. Un anfitrión aporta el flujo de bytes y el
encuadre (un mensaje JSON-RPC por línea), y llama a `handle` por cada línea.

El binario hace exactamente eso con la entrada y la salida estándar detrás de
`midori run --serve-mcp`: un hilo lee una línea, se la pasa a un `LiveScene` y
escribe lo que vuelve, con un vaciado por mensaje. Cerrar la entrada es cómo el
cliente dice que ha terminado, y entonces la ventana se cierra. Un anfitrión que
prefiera usar un transporte HTTP o websocket implementa el mismo bucle; nada en
los verbos cambia.

Véase también: [la línea de comandos](cli.md) · [arquitectura](architecture.md)
