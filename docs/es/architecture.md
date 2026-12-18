# Arquitectura

El espacio de trabajo es una pila de crates con una sola dirección de
conocimiento. Cada capa puede conocer las capas que tiene debajo y nada por
encima.

## Qué puede saber cada crate

| Crate | Posee | No debe |
| --- | --- | --- |
| `midori-scene` | La envoltura: esquema, id, ventana, cámara, nodos | Conocer una clase; depender de Bevy |
| `midori-plugin` | Manifiesto, registro, `ScenePlugin`, despachador | Nombrar una clase oficial |
| `midori-engine` | El cableado de Bevy: montaje, cámaras, el informe | Contener lógica específica de una clase |
| `midori-cli` | El análisis de argumentos y los códigos de salida; la lógica en `src/lib.rs` | Poseer el comportamiento de renderizado |
| `midori-mcp` | Los verbos y el adaptador de mensajes | Saber de fotogramas o ventanas |
| `midori-audio` | El reloj maestro de audio y el marcador de ritmo de vídeo | Depender de un dispositivo |
| `packages/*` | Las clases oficiales | Depender del motor, de la CLI, del crate de escena o de otro plugin |

`midori-scene` depende de `serde`, `thiserror` y `toml` y de nada más. Por eso
la envoltura se puede analizar y comprobar en cualquier sitio — un script de
compilación, una tubería de contenido, un navegador — y por eso "una escena es
un documento de configuración" es una propiedad del grafo de crates y no una
aspiración.

`packages/*` dependen de `midori-plugin` y de Bevy, más los crates sobre los que
se construyen los tipos de configuración del contrato. Las pruebas del crate
raíz leen el manifiesto de cada plugin con un analizador de TOML y fallan ante
cualquier cosa fuera de esa lista, así que un plugin que echa mano del motor es
una prueba en rojo y no un comentario de revisión.

El crate raíz reexporta las capas y arma el registro oficial en
`official_plugins()`. Es la única dependencia que necesita una aplicación.

## Por qué el motor no contiene ninguna clase

El motor lee un documento, monta cada nodo mediante el plugin que posee su
clase, crea una cámara e informa de lo que salió mal. Nunca mira el `config` de
un nodo, y no nombra ninguna clase.

Eso se hace cumplir, no solo se pretende. Una prueba del crate raíz escanea los
fuentes de `midori-scene`, `midori-plugin` y `midori-engine` en busca de un
literal de cadena que empiece un espacio de nombres conocido (`"ui.`, `"light.`
…) y falla si aparece uno. El escáner lee Rust como es debido — cadenas normales
y crudas, caracteres, comentarios de bloque anidados — así que un literal
escondido en un comentario o partido entre líneas se encuentra igual, y un
fichero que no puede leer es en sí mismo un fallo. Una segunda prueba afirma
exactamente la tabla de clase y propietario del registro, incluido que cada
clase tiene un solo dueño, así que añadir una clase sin un plugin también sale
en rojo.

La razón no es la pureza. Cada capacidad que vive en el motor es una capacidad
que un plugin de terceros no puede reemplazar, y el segundo camino de
renderizado que crea un caso especial es el que se desvía. El trabajo del motor
es la parte que es igual para toda clase: la envoltura, el acople, la cámara y
el informe.

## La tubería, del documento a las entidades

1. `midori-scene` analiza el TOML y comprueba la envoltura: esquema, ids,
   clases, transformaciones finitas, los números de la cámara. `midori validate`
   informa de eso y de las comprobaciones propias de cada plugin.
2. `midori-engine::mount_into_world` crea una raíz de escena que lleva una
   `Transform` y una `Visibility` propias, porque un sprite propaga su
   transformación a su padre y Bevy avisa de un padre que no tiene ninguna;
   luego `midori-plugin::mount_nodes` recorre el árbol.
3. Para cada nodo el despachador encuentra el plugin que posee su clase, lee el
   `space` de la clase y decide el acople: `ChildOf` para un nodo de mundo o
   para un nodo de interfaz dentro de una interfaz; una creación sin padre para
   un nodo de interfaz cuyo padre no lo es; un rechazo para un nodo de mundo
   dentro de una interfaz.
4. Crea la entidad del nodo con `SceneNodeRef` (id, clase, plugin propietario) y
   `SceneParent` (dónde lo escribió el documento), e inserta la `Transform` — la
   declarada, o la identidad para un nodo de mundo.
5. Llama al `mount` del plugin con el nodo y un `MountCtx`. El plugin añade
   componentes y puede crear hijos; salvo que se haga cargo del montaje de los
   hijos, los hijos de escena del nodo se montan de la misma manera en cuanto
   vuelve.
6. Los errores se recogen en vez de lanzarse. Un nodo rechazado se lleva su
   subárbol consigo, los hermanos siguen, y el informe llega a `SceneReport` —
   que es lo que imprime `validate` y de lo que se decide el código de salida de
   una imagen fija.

Una escena mostrada mientras se edita no se parchea hacia el documento nuevo.
`reconcile_into_world` recorre el árbol mostrado y el nuevo a la vez y cambia
solo lo que cambió la edición: un subárbol intacto se deja en paz, a un nodo que
se movió se le fija la transformación, un nodo cuyo config cambió se ofrece a su
plugin para un `refresh` en el sitio, y todo lo demás se desmonta y se monta
otra vez.

## Dos relojes

Dos recursos de reloj viven en el contrato, porque dos plugins pueden
necesitarlos ambos y los plugins no pueden depender unos de otros.

`SceneClock::seconds` es el tiempo de escena. `SceneFrame::number` es una cuenta
de fotogramas renderizados. La aplicación que muestra la escena avanza ambos: el
carril con ventana avanza el reloj con el delta propio de cada fotograma y el
contador de fotogramas exactamente en uno; un carril de imagen fija fija ambos —
`--at 3` es el segundo tres, convertido a un número de fotograma por el
`frame_rate` del documento — y los congela.

**Todo lo que decide cómo se ve una escena en un momento lee el reloj de
escena.** Las pistas de animación, una cámara en órbita, el movimiento de un
campo de partículas: todos preguntan a `SceneClock`, y por eso `render --at 2`
da la imagen del segundo dos por muchos fotogramas que haya necesitado el
rasterizador por software para llegar allí, y por eso dos ejecuciones de la
misma escena se comparan.

**Todo lo que mide esta máquina lee el tiempo de pared.** `Time::delta_secs()`
es el hueco entre dos fotogramas en este anfitrión, y el presupuesto de
partículas se calcula a partir de él, porque el presupuesto es una pregunta
sobre la máquina y no sobre la escena. El perfilador de fotogramas mide los
fotogramas con un reloj de pared por la misma razón. Un plugin que lee los dos
es un diseño y no un error — `midori-particles` lo hace, una mitad para cada
pregunta — pero qué mitad es cuál está escrito en el punto de la llamada.

Véase también: [plugins](plugins.md) · [verificación](verification.md)
