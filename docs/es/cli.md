# La línea de comandos

El binario es `midori`. Analiza los argumentos en
`packages/midori-cli/src/main.rs` y hace todo lo demás en
`packages/midori-cli/src/lib.rs`, donde se puede probar sin pantalla. Los once
subcomandos se reparten en cuatro grupos.

Qué necesita cada comando, sin rodeos. `validate`, `plugins`, `timebase`,
`physics`, `play` y `pack` no necesitan ni pantalla ni GPU: leen el documento,
mezclan muestras o avanzan una simulación. `render`, `profile` y `frames`
necesitan una GPU pero ningún servidor de pantalla, porque dibujan en una
textura en lugar de en una ventana. `run` y `edit` necesitan una pantalla,
porque una ventana es lo que son.

## Inspeccionar

### `validate <scene>`

Analiza el documento, ejecuta las reglas de la envoltura y las comprobaciones
propias de cada plugin, e imprime cada nodo junto al plugin que lo interpretó, y
luego `N issue(s)`. Los avisos se imprimen con un `!` delante y nunca cambian el
código de salida. Sale con 1 cuando hay cualquier problema.

### `plugins`

Imprime `8 plugin(s)`, luego una línea por clase: la clase, el plugin que la
posee y el resumen del manifiesto de ese plugin.

### `timebase [--seconds N] [--fps N] [--sample-rate N] [--jitter S] [--verbose]`

Mide el ritmo del vídeo contra el reloj de audio e imprime el informe por
fotograma. `--jitter` hace que los fotogramas lleguen tarde en ráfaga para que
el marcador de ritmo tenga algo que corregir. Valores por defecto: 30 segundos,
30 fps, 48.000 Hz, sin jitter. Sin ventana, sin tarjeta de sonido, sin GPU.

## Renderizar

### `render <scene> --out <path.png>`

El carril de imagen fija. La cámara dibuja en una textura y los píxeles vuelven
por la propia ruta de captura del renderizador, así que no interviene ningún
servidor de pantalla. Opciones: `--frames N` (no antes de este fotograma — la
captura además espera hasta que no quede nada por compilar), `--views N` (de 1 a
64, escribiendo `<name>-1.png` y así), `--timeout S` (60 por defecto, contado
desde la petición), `--at S` (fija el reloj de escena en ese segundo), y
`--target <id>` (lee la imagen de esa entrada `[[cameras]]` en lugar de la de la
cámara principal). Solo se escribe `.png`; otra extensión se rechaza antes de
crear nada.

### `profile <scene> --out <csv>`

Un carril de imagen fija con otro final: la misma aplicación sin ventana,
dirigida por este programa, medida paso a paso. `--frames N` (300 por defecto),
`--timeout S` (300 por defecto), `--at S`, `--gpu-sync` (espera a que la cola de
la GPU termine cada fotograma medido) y `--breakdown` (registra cada
planificador principal por separado). El CSV es una línea por fotograma, para
que el resumen se pueda recalcular en otro sitio.

### `frames <scene> --out <dir>`

Escribe `frame-00001.png` y siguientes, uno por fotograma, con el reloj fijado
en el momento de cada fotograma, más `sound.wav` mezclado para la misma
duración. `--seconds` (2 por defecto), `--fps` (12 por defecto), y
`--encode <path>` para que ffmpeg los una. Sin ventana; el tope de fotogramas es
10.000.

## Dirigir

### `run <scene>`

Muestra la escena en una ventana. Junto a `edit`, uno de los dos comandos que
necesitan una pantalla. `--screenshot <path>` toma una imagen fija en cuanto la
escena se ha asentado y sale; `--frames`, `--views`, `--timeout` y `--at`
funcionan como en `render`. `--resize WxH` redimensiona la ventana después de
montar y antes de la captura, lo que ejercita la ruta de redimensionado en
tiempo de ejecución que un documento que solo declara su tamaño nunca recorre;
requiere `--screenshot` y entra en conflicto con `--watch`. `--watch` relee el
fichero cada cincuenta milisegundos y muestra el documento nuevo, conservando el
antiguo cuando los plugins lo rechazan. `--serve-mcp` sirve la superficie de
herramientas por la entrada y la salida estándar; `--capture-dir <dir>` escribe
imágenes `frame-<n>.png` y un `edits.jsonl` junto a ellas mientras sirve o
vigila.

### `edit <scene>`

Abre la escena con un panel de egui al lado. Cada cambio que hace el panel es la
misma llamada `object.update` que hace un agente, contra una revisión esperada.
También necesita una pantalla. `--screenshot`, `--frames`, `--timeout` y `--at`
como arriba; `--set node.axis=value` aplica una edición antes del primer
fotograma.

### `play <scene> --audio <path.wav>`

Mezcla los sonidos de la escena en un único WAV y avanza el reloj por las
muestras que ese fichero ocupa de verdad, bloque a bloque, exactamente como lo
haría la llamada de vuelta de un dispositivo. Luego imprime la cuenta por
fotograma de cuánto se alejó cada fotograma de vídeo del sonido. `--seconds`
(30), `--fps` (30), `--sample-rate` (48.000), `--channels` (de 1 a 8, 1 por
defecto), `--frames <csv>` para la tabla por fotograma. Sin tarjeta de sonido,
sin ventana. Sale con 1 cuando la ejecución no pasa sus propias comprobaciones
de sincronización.

### `physics <scene> --out <csv>`

Ejecuta la física de la escena durante `--steps` pasos (10.000 por defecto) y
escribe una línea por nodo y por paso. Sin renderizador, sin pantalla: este es
el carril en el que se comprueba la afirmación de determinismo.

## Componer

### `pack <scene> --out <dir>`

Reúne los ficheros que nombra el documento en un paquete: los bytes,
direccionados por contenido bajo `files/`, un `scene.toml` cocinado en el que
cada clave con valor de fichero nombra la copia empaquetada, y un manifiesto
`pack.toml`. Qué claves son ficheros es respuesta de los plugins, no de este
comando — aquí no se nombra ninguna clase. `--check` verifica un paquete contra
la escena en lugar de escribir uno, y sale con 1 si no coincide.

## Códigos de salida

| Código | Significado |
| --- | --- |
| 0 | El comando hizo su trabajo. |
| 1 | La escena está mal: TOML inválido, una regla de la envoltura rota, una clase sin dueño, un paquete que no coincide. |
| 2 | La herramienta no pudo hacer su trabajo: un argumento inválido, un fichero ilegible, una imagen fija sin guardar. |
| 3 | Se pidió una captura y nunca se tomó antes de agotarse su tiempo límite. |
| 4 | Un activo de la escena no se pudo cargar, así que la imagen fija habría sido la escena sin él. |

`render`, `profile`, `physics`, `frames`, `pack` y `run` hacen la comprobación
que hace `validate`, sobre los mismos ficheros, antes de hacer nada: una escena
que la falla sale con 1 antes de que se abra una ventana o se dibuje una imagen.
`play` la hace dentro de la mezcla. `edit` abre el documento tal como está, que
es lo que lo hace útil para arreglarlo. Los argumentos inválidos son cosa de
clap, y clap sale con 2.

Véase también: [documentos de escena](scene-document.md) · [MCP](mcp.md)
