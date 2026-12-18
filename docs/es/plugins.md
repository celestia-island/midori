# Plugins

Un plugin es el intérprete de una parte de la configuración fija de la escena.
Trae un manifiesto que nombra las clases de nodo que posee, y el motor le
entrega cada nodo de esas clases, configuración en crudo incluida. Añadir una
capacidad es añadir un plugin; el motor no cambia.

## El manifiesto

El fichero es `akivili.plugin.toml`, un manifiesto de plugin de akivili en
esquema 1, y las reglas son las de akivili: `schema` tiene que ser `1`, `id`
encaja con `^[a-z0-9][a-z0-9-]*$` y es único en un registro, `version` es
SemVer, `provider` no puede estar vacío, y las claves de idioma de `title_i18n`
y `description_i18n` tampoco pueden estarlo. Las claves que este crate no tipa —
las propias de akivili `[[resources]]`, `[[agents]]`, `capabilities` — se
conservan literalmente en vez de rechazarse, así que el manifiesto sigue siendo
cargable por un anfitrión de akivili.

Lo que midori añade es una sección:

```toml
schema = 1
id = "midori-ui"
version = "0.1.0"
provider = "official"
form = "scene.native"

[[scene.kinds]]
kind = "ui.node"
summary = "A flexbox container: size, padding, gap, alignment, background."
space = "interface"
```

Una declaración de clase lleva tres campos. `kind` es el nombre que escribe un
nodo de escena y necesita al menos dos segmentos de slug separados por puntos;
`summary` es una frase para los listados y no puede estar vacío; `space` es
`world` o `interface` y vale `world` por defecto. La sección tiene que nombrar
al menos una clase, una clase no puede aparecer dos veces en un mismo
manifiesto, y dos plugins no pueden reclamar una misma clase.

`form` es un vocabulario cerrado con una entrada: `"scene.native"`, un plugin
compilado dentro del binario. `"wasm.component"` es la forma dinámica de akivili
y se rechaza con una explicación — es la vía planeada, no una soportada.

## El contrato

`ScenePlugin` tiene dos métodos obligatorios y cinco con cuerpo por defecto.

| Método | Qué hace |
| --- | --- |
| `manifest` | El manifiesto que nombra las clases que posee el plugin. |
| `mount` | Dibuja un nodo de una clase propia; lo rechaza con un `MountError`. |
| `refresh` | Aplica un `config` cambiado al nodo sobre el que está, o pide que se le monte otra vez. |
| `build` | Añade los sistemas en tiempo de ejecución del plugin, una vez, antes de que se monte la escena. |
| `files` | Los pares `(config key, path)` del nodo, para una tubería de contenido. |
| `owns` | Si el plugin posee una clase, según su manifiesto. |
| `title` | El título del plugin para un idioma, recurriendo a su descripción y luego a su id si falta. |

`mount` corre una vez por cada nodo de una clase que el plugin posee. El plugin
lee el `config` del nodo — rechazando el nodo con un `MountError` cuando está
mal — añade componentes con `MountCtx::insert`, y puede crear sus propias
entidades bajo el nodo con `MountCtx::with_children`. Un plugin que nunca llama
a `mount_children` hace que los hijos de escena del nodo se monten por él como
hijos de la entidad del nodo; uno que la llama se hace cargo, y lo que montó es
todo lo que se monta.

`refresh` corre cuando una escena mostrada mientras se edita tiene un nodo cuyo
`config` cambió. El nodo conserva su entidad, su transformación y sus hijos; el
plugin reemplaza lo que puso allí y devuelve `Refreshed::Applied`, o dice
`NeedsMount` y el nodo se monta otra vez. El valor por defecto es `NeedsMount`:
siempre correcto, solo menos estable.

`files` devuelve las rutas exactamente como están escritas, relativas al
directorio propio de la escena. Todo lo que un plugin crea tiene que colgar de
la entidad del nodo: una escena mostrada mientras se edita se retira y se vuelve
a montar tras cada cambio, y lo que sale es la entidad del nodo y todo lo que
hay debajo, así que una entidad creada suelta en el mundo sobreviviría a su
nodo. El estado que no es una entidad — una voz, un handle, una entrada en un
recurso — es cosa del plugin liberarlo cuando su nodo se va, mediante
`RemovedComponents<SceneNodeRef>`.

## Los dos espacios

Una clase declara un `space`, y solo el espacio decide cómo acopla el
despachador un nodo a su padre.

| nodo | padre | se acopla con |
| --- | --- | --- |
| mundo | mundo, o la raíz de la escena | `ChildOf` — hereda la transformación |
| interfaz | interfaz | `ChildOf` — un árbol de UI dentro de un árbol de UI |
| interfaz | mundo, o la raíz de la escena | nada: se monta como raíz de UI |
| mundo | interfaz | se rechaza |

La tercera fila es lo que Bevy exige a un árbol de UI: su raíz es un `Node` sin
padre, y un `Node` bajo cualquier otra cosa nunca se maqueta. El despachador
sube ese nodo a la cima y anota dónde se escribió en `SceneParent`. La cuarta
fila se rechaza porque un nodo de interfaz no tiene transformación con la que
colocar a un hijo; un `transform` escrito en uno se rechaza por la misma razón.

Un nodo rechazado no aborta la escena: el error se anota, el nodo y todo lo
escrito debajo se quedan fuera, y el montaje continúa con los hermanos — así un
autor ve todos los problemas de una pasada, y cada mensaje dice cuánto del
documento se lleva consigo.

## La transformación pertenece al despachador

El despachador escribe `[nodes.transform]` en la entidad del nodo, y la
identidad cuando el documento no escribe ninguna. Un plugin no debe
sobrescribirla: escribir `Transform::from_scale(..)` en el nodo borra su
traslación, todos los modelos pasan a estar en el origen, y la imagen parece
"solo se dibujó uno de ellos". La escala pertenece a la entidad hija que lleva
el activo; la traslación pertenece al nodo.

## De qué puede depender un plugin

Un plugin oficial depende de `midori-plugin` y de Bevy, más los crates sobre los
que se construyen los tipos de configuración del propio contrato — `serde`,
`thiserror` y, para el plugin de física cuyo trabajo es ejecutar un motor de
física, `rapier3d`. No puede depender del motor, de la CLI, del crate de escena
ni de otro plugin. Las pruebas del crate raíz leen cada `packages/*/Cargo.toml`
con un analizador de TOML y hacen cumplir esa lista: la frontera es un hecho, no
una convención.

## El conjunto oficial

Ocho plugins poseen veintidós clases.

| Plugin | Clases | Qué interpreta |
| --- | --- | --- |
| `midori-ui` | `ui.node`, `ui.text` | Contenedores flexbox y tramos de texto, en el espacio de interfaz. |
| `midori-shape` | `shape.rect` | Un rectángulo relleno alineado a los ejes, como un sprite de Bevy. |
| `midori-model` | `model.gltf` | Un activo glTF en espacio de mundo, tintado o dibujado tal como lo dejó su autor; un clip de animación del propio archivo también se reproduce con el reloj de la escena. |
| `midori-light` | ocho clases `light.*` | Lámparas que la escena coloca ella misma. |
| `midori-anim` | `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm` | Fotogramas clave en un eje o en los tres a la vez — lineales, suaves (la spline cúbica de three.js) o discretos; una línea de tiempo de estados con nombre. |
| `midori-sound` | `sound.bus`, `sound.wav` | Un grupo de sonidos con nombre; un WAV desde un momento. |
| `midori-physics` | `physics.world`, `physics.body` | Gravedad y longitud de paso; una forma con masa. |
| `midori-particles` | `particles.field` | Un campo de partículas que se ralea cuando los fotogramas llegan tarde. |

Las ocho son `light.ambient`, `light.directional`, `light.environment`,
`light.headlight`, `light.hemisphere`, `light.point`, `light.rect` y
`light.spot`. Solo `ui.node` y `ui.text` declaran `space = "interface"`; toda
otra clase está en espacio de mundo. `midori plugins` imprime esta tabla desde
los manifiestos, y `midori validate` nombra el plugin propietario de cada nodo.

Véase también: [documentos de escena](scene-document.md) · [qué puede saber cada crate](architecture.md)
