# Verificación

El repositorio se verifica a sí mismo en dos mitades. La puerta es la rápida:
formato, clippy, pruebas unitarias, la comprobación de licencias y la autoprueba
de cada herramienta bajo `tools/`. Nada en ella ejecuta el binario. La pasada de
verificación es la lenta: `tools/verify.py` contiene 166 carriles (cuatro de ellos en un navegador) que ejecutan
el binario real, e imprime lo que dijo cada uno y cuánto tardó.

La división existe porque las dos mitades pueden ver cosas distintas.

## Qué puede ver una prueba unitaria, y qué solo un píxel

Las pruebas unitarias de aquí corren sin renderizador: un `World` de Bevy
desnudo, o una aplicación avanzada a mano. Eso basta para el despachador, las
reglas de la envoltura y el `mount` de un plugin, y no puede ver lo siguiente,
todo lo cual ocurrió:

- un bloqueo mutuo en el primer fotograma, porque un sistema retenía un cerrojo
  de flujo estándar mientras el registrador de Bevy intentaba escribir desde
  otro hilo;
- un nodo de UI que se montó correctamente y nunca se maquetó, porque su raíz
  tenía un padre que Bevy no trata como raíz de UI;
- una captura tomada antes de que la tubería de renderizado terminara de
  compilar, que es una imagen de parte de la escena.

Ninguno de esos es una afirmación sobre una estructura de datos; cada uno es una
afirmación sobre píxeles, así que cada uno necesita un carril que renderice y
mire. El complemento también se cumple: un píxel no te puede decir si se soltó
un handle de activo, y una prueba unitaria sí. El trabajo de los carriles es la
parte que una prueba unitaria no alcanza.

## Imágenes fijas

Una **imagen fija** es un fotograma del binario real, comprobado contra una
especificación junto a la escena: `scenes/hello.toml` se comprueba contra
`scenes/hello.still.toml`. `tools/still.py` la renderiza (bajo `xvfb-run` cuando
no hay pantalla) y `tools/check_still.py` lee el PNG. Una especificación dice:

```toml
size = [640, 400]

[[samples]]
name = "background"
at = [4, 4]
color = "#0b1020"

[[counts]]
name = "the model the scene puts on the left"
color = "#58a6ff"
at_least = 3000
```

`size` es opcional y afirma las dimensiones exactas de la imagen. Una entrada
`[[samples]]` afirma que un píxel es (casi) un color; una entrada `[[counts]]`
afirma que un color cubre al menos `at_least` píxeles, y opcionalmente como
mucho `at_most`. Los colores se comparan por canal con una tolerancia de 6 sobre
255, porque el rasterizado y el suavizado de bordes del texto mueven un canal
una unidad o dos. Una especificación que no declara ninguna expectativa se
rechaza en lugar de darse por buena: una comprobación que no puede fallar no
protege nada.

La imagen fija no se toma en un fotograma fijo. Nada que necesite una tubería se
dibuja hasta que la tubería está compilada, y un rasterizador por software se
toma su tiempo con eso: una captura forzada a un número de fotograma se midió
incompleta en todos los fotogramas del 6 al 15 en algunas ejecuciones. Así que
el binario espera hasta que al renderizador no le queda nada por compilar, y
`--frames` solo dice "no antes de este fotograma".

## Tableros

Un **tablero** pone la escena en momentos con nombre y la sostiene contra
fotogramas de referencia — `tools/board.py`, especificación `*.board.toml`. Es
el formato para escenas que se mueven, y para comparar con otro renderizador.

```toml
moments = [0.0, 1.0]

[[moves]]
name = "the holographic station"
from = 0.0
to = 1.0
within = [290, 451, 512, 634]
at_least = 20000

[[agreement]]
name = "the hologram, as the browser draws it"
reference = "reference/t0.png"
at = 0.0
within = [290, 451, 512, 634]
max_mean_difference = 7.6
min_correlation = 0.93
```

`moments` es obligatorio y no vacío. `[[moves]]` afirma que al menos N píxeles
cambian entre dos de esos momentos dentro de un rectángulo y nada fuera de él;
`[[silhouette]]` compara el contorno iluminado con un PNG de referencia por
intersección sobre unión; `[[patches]]` compara el color medio de un rectángulo
con una referencia; y `[[agreement]]` es el más estricto — cada píxel dentro de
una ventana contra el de la referencia, como diferencia absoluta media y la más
débil de las tres correlaciones de canal. Un píxel está *iluminado* cuando
difiere del negro en más de `lit` (8 por defecto). La referencia se compara tal
como está; nada se escala ni se desplaza para hacerla encajar. Los rectángulos
`chrome` marcan partes de una referencia que son mobiliario de la página y no la
escena, y se excluyen. Una especificación que no declara ninguna expectativa se
rechaza.

## Una comprobación tiene que poder fallar

Cada herramienta de línea de comandos bajo `tools/` tiene un `--selftest`, y la
puerta los ejecuta todos. Una autoprueba comprueba el propio juicio de la
herramienta sobre entradas cuya respuesta se conoce: una especificación de
imagen fija con un tamaño equivocado tiene que fallar, una tolerancia de 3000
tiene que rechazarse por inutilizable, un tablero sin secciones tiene que
rechazarse. Sin eso, una herramienta que pasara todo en silencio se vería
exactamente igual que una puerta en verde.

Los carriles sostienen la misma regla de otra forma: hay que mostrar que la
comprobación muerde. `tools/determinism.py` ejecuta una escena dos veces y
compara las trazas byte a byte, y luego ejecuta una escena *cambiada* y exige
que la comparación difiera — si no, la primera comparación estaba comparando
nada con nada. `scenes/bench/two.toml` existe por la misma razón: dos modelos en
dos colores en dos posiciones. Un plugin que pierde la traslación que la escena
le dio los superpone y una de las dos cuentas de la imagen fija se va a cero;
una escena con un solo modelo no puede ver ese defecto en absoluto.

El mismo razonamiento produjo `tools/scenes_validate.py`, que ejecuta
`midori validate` sobre cada `{scenes,packages/midori-web/scenes}/**/*.toml` que sea un documento de escena,
porque una escena que nadie lee se puede pudrir en su sitio. Omite por nombre
`*.still.toml`, `*.board.toml`, `*.av.toml`, `*.session.toml` y `*.film.toml`:
esos son documentos *al lado* de una escena.

## El corpus de paridad

Las comparaciones contra three.js y contra el tablero de visualización de un
cliente son la evidencia más específica del repositorio, y el corpus que
necesitan no está en el árbol publicado, porque parte de él son datos de
producción de la base de datos de un cliente y el resto son cientos de megabytes
de carga binaria.

`tools/parity_corpus.py` es el camino de vuelta. `--status` informa de cada
directorio movido como presente, parcial o ausente, con lo que falta;
`--restore` copia los ficheros archivados de vuelta tras verificar cada hash
contra el manifiesto del archivo, y rechaza toda la restauración si el árbol ya
contiene un fichero con otros bytes; `--archive <dir>` nombra el archivo.
`tools/verify.py` conserva cada carril que necesita el corpus e imprime como
SKIPPED un carril cuyo documento de escena ya no está, nombrando la ruta que
falta y este comando — un carril que desapareciera en silencio no protegería
nada mientras el resumen siguiera diciendo "todos los carriles pasaron".

Véase también: [la línea de comandos](cli.md) · [arquitectura](architecture.md)
