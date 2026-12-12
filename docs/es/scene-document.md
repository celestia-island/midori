# Documentos de escena

Una escena es un único documento TOML. `midori-scene` posee la envoltura: el
número de esquema, el id de la escena, una ventana opcional, una cámara, cámaras
fuera de pantalla y un árbol de nodos. Lo que un nodo *significa* pertenece al
plugin que posee su clase.

## El documento

Exactamente seis claves de nivel superior; cualquier otra produce un error de
análisis que las enumera. `schema` e `id` son obligatorias, el resto vale por
ausencia o por vacío. `id` es un slug (`^[a-z0-9][a-z0-9-]*$`). `window` dice
cómo se crea la ventana, `camera` cómo se mira la escena, `cameras` nombra
vistas fuera de pantalla y `nodes` contiene las raíces. Un array `nodes` vacío
es un problema y no una escena válida — salvo que la cámara declare un skybox,
que ya es una imagen por sí solo.

`schema` tiene que ser `1`. Cualquier otro valor se rechaza con
`unsupported schema 2 (this engine speaks schema 1)`: el número es una alarma de
compatibilidad hacia adelante, de modo que un motor antiguo rechaza un documento
más nuevo en vez de ignorar claves que no entiende.

## La envoltura del nodo

```toml
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
```

Solo se permiten `id`, `kind`, `transform`, `config` y `children`. Una sexta
clave falla el análisis con `unknown field … expected one of …`, así que una
errata nunca puede tomarse por configuración de un plugin, y la configuración de
un plugin nunca puede ocultar una clave de la envoltura. `config` llega al
plugin exactamente como está escrito. `id` es único en todo el árbol; `kind`
necesita al menos dos segmentos de slug separados por puntos, y el espacio de
nombres mantiene aparte las clases de dos plugins.

## Transformación

`x`, `y` y `z` valen `0.0` por defecto. `rotate` es una rotación de Euler x-y-z
intrínseca en radianes, por defecto `[0, 0, 0]`; `scale` es un tamaño no
uniforme, por defecto `[1, 1, 1]`, donde el cero y los valores negativos son
legales porque describen geometría oculta y reflejada. Ambas se omiten de la
forma serializada cuando están por defecto, así que un documento más antiguo se
relee sin cambios. Un nodo de mundo siempre recibe una `Transform`, la declare o
no: una entidad sin una queda fuera de la jerarquía de transformaciones, así que
la propagación se detiene en ella, todo lo que está debajo conserva una
transformación global nula y se dibuja en el origen, y nada escribe una sola
línea en el log. Los nodos de interfaz son al revés: los posiciona la UI de
Bevy, así que un `transform` escrito en uno se rechaza en lugar de ignorarse en
silencio.

## Ventana y cámara

En `[window]`, `title` vale por defecto el id de la escena, `width` y `height`
1280 por 720 píxeles lógicos (ambos positivos), `resizable` verdadero, y
`background` el color de borrado de Bevy como cadena hexadecimal. `frame_rate`
vale 60 por defecto y no marca el ritmo de una escena en ejecución: convierte
segundos de escena en el contador de fotogramas que leen las pistas
sincronizadas por fotograma. `[camera]` ausente significa una escena plana.

| Campo | Defecto | Significado |
| --- | --- | --- |
| `mode` | `"2d"` | `"2d"` o `"3d"`. |
| `fov` | `45.0` | Campo de visión vertical, grados, `0..180`. |
| `position`, `look_at` | `[0,0,0]` | Una cámara 3D no puede mirar al punto donde está. |
| `tonemapping`, `exposure` | ausente | Ninguna curva; la exposición de cámara física de Bevy. |
| `lights` | `"default"` | `"scene"` coloca cada luz, así que el motor no añade ninguna. |
| `projection`, `orbit` | perspectiva, ausente | Ambas se explican más abajo. |
| `fog`, `skybox` | ausente | Niebla por distancia; un cielo detrás de todo. |

`lights = "default"` añade un sol de 1500 lux y un relleno de 80 unidades a una
escena 3D; `"scene"` no añade ninguno de los dos y vacía la ranura ambiental
global de Bevy, que es la ranura que lee el shader. La forma ortográfica fija la
altura y deja que la anchura siga la relación de aspecto, con `near` y `far` por
defecto en `0.1` y `100.0`. La forma de órbita mueve la cámara desde el reloj de
escena, así que `render --at 2` es la imagen del segundo dos; `phase_degrees`
vale `0.0` por defecto. La trayectoria de la órbita es
`(r·sinθ, r·sinθ, r·cosθ)`: x e y toman ambas el seno, lo que es un círculo en
el plano `x = y`, no un anillo de distancia constante. La rareza se reproduce a
propósito — es lo que dibujan los ejemplos de three.js que se están midiendo.

```toml
projection = { kind = "orthographic", frustum_height = 50.0 }

[camera.orbit]
radius = 5.0
degrees_per_second = 6.0
```

## Cámaras fuera de pantalla y activos

`[[cameras]]` monta cámaras que dibujan el mismo mundo en imágenes con nombre en
lugar de en la ventana. El id es un slug, único entre las entradas; `mode` es 3D
por defecto y una cámara fuera de pantalla 2D se rechaza; `fov` vale 45 por
defecto y `width` y `height` 256. La niebla, el mapeo tonal y la exposición
vienen de la cámara principal a menos que la entrada declare los suyos. `layers`
nombra opcionalmente de 1 a 16 capas de renderizado en `0..=15`, y
`render --target side` lee la imagen de esa entrada a su propio tamaño.

Una ruta en el `config` de un nodo — un modelo, una tipografía, un sonido — es
relativa al directorio que contiene el documento de escena, no al directorio de
trabajo. El servidor de activos rechaza una ruta absoluta fuera de esa raíz, así
que una escena no puede salir de su propio directorio. `midori pack` copia los
ficheros que nombra un documento junto a una copia cocinada del mismo, para una
máquina sin el directorio del autor.

## Un ejemplo completo

```toml
schema = 1
id = "two"
[window]
width = 640
background = "#0b1020"
[camera]
mode = "3d"
position = [0.0, 1.2, 5.4]
look_at = [0.0, 0.0, 0.0]
tonemapping = "none"
lights = "scene"
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
color = "#58a6ff"
[[nodes]]
id = "right"
kind = "model.gltf"
[nodes.transform]
x = 1.5
[nodes.config]
asset = "cube.glb"
color = "#f78166"
```

Ambos cubos están donde los pone `[nodes.transform]`, y `lights = "scene"` deja
el mundo iluminado por nada de lo que añadió el motor. Qué clases existen, y qué
claves de `config` significan algo, es cosa del
[capítulo de plugins](plugins.md).

Véase también: [plugins](plugins.md) · [la línea de comandos](cli.md)
