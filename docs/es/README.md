<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>Un motor de escenas: las escenas son ficheros de configuración, los plugins las interpretan, Bevy las dibuja</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · [한국어](../ko/README.md) · [Français](../fr/README.md) · **Español** · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

Una escena es un único documento TOML. Nombra nodos; cada nodo dice qué clase de cosa
es; el plugin que posee esa clase lee la configuración escrita en el nodo y la dibuja con
[Bevy](https://bevyengine.org/). El motor lee la envoltura, encuentra el plugin y le entrega
el nodo — nunca llega a saber qué es un modelo, una lámpara o una etiqueta de texto.

Así que añadir una capacidad no significa modificar el motor. Significa añadir un plugin:
un manifiesto que declara qué clases de nodo interpreta, y un tipo que lee esos nodos. Las
funcionalidades oficiales también son plugins; el motor no recibe ningún caso especial.

## Una escena, completa

```toml
schema = 1
id = "hello"

[window]
title = "midori — hello"
width = 1280
height = 720
background = "#0b1020"

[[nodes]]
id = "root"
kind = "ui.node"
[nodes.config]
width = "100%"
height = "100%"
direction = "column"
align = "center"
justify = "center"

  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Aquí nada se maquetó en Rust."
  size = 48
  color = "#e6edf3"
```

Las claves de envoltura de un nodo son exactamente `id`, `kind`, `transform` y `config`
(más `children`). Cualquier otra cosa se rechaza, así que una errata nunca puede tomarse
por configuración de un plugin — y la configuración de un plugin nunca puede ocultar la
envoltura.

## Lo que se entrega

| Capa | Crates |
| --- | --- |
| Contrato | `midori-scene` (la envoltura del documento), `midori-plugin` (manifiesto, registro, despachador) |
| Ejecución | `midori-engine` (cableado de Bevy), `midori-cli` (el binario `midori`), `midori-audio` (reloj de audio), `midori-mcp` (protocolo a nivel de objeto) |
| Plugins oficiales | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

Ocho plugins interpretan veintidós clases de nodo: `ui.node`, `ui.text`, `shape.rect`,
`model.gltf`, las ocho clases `light.*`, `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm`, `sound.wav`,
`sound.bus`, `physics.world`, `physics.body` y `particles.field`.

## Inicio rápido

```bash
cargo run -- validate scenes/hello.toml               # analizar y comprobar, no abre ventana
cargo run -- plugins                                  # las clases y quién las posee
cargo run -- run scenes/hello.toml                    # abrir una ventana y dirigirla
cargo run -- render scenes/hello.toml --out hello.png # una imagen fija, sin servidor de pantalla
```

`render` dibuja en una textura en lugar de en una ventana, así que no necesita servidor de
pantalla ni superficie Vulkan. Las escenas bajo `scenes/` son los ejemplos; las que están
junto a un `*.still.toml` son las que los carriles de prueba afirman píxel a píxel.

## Estado

El motor, el contrato de plugins y los plugins oficiales funcionan: las escenas de ejemplo
se renderizan, un cliente MCP puede editar una escena en ejecución objeto por objeto, el
reloj de audio marca el ritmo de los fotogramas a partir de muestras reales, las pistas de
animación se guían por segundos de escena y no por el reloj de pared, y el carril de física es
reproducible bit a bit entre ejecuciones.

Lo que todavía no está, dicho sin rodeos: no hay carga de plugins de terceros en tiempo de
ejecución (el conjunto oficial va compilado dentro); `midori-mcp` es independiente del
transporte — el binario lo sirve por la entrada y la salida estándar, y cualquier otro
transporte es cosa del anfitrión; y la estratificación del cómputo en GPU está detenida en vez
de entregada. La lista completa está en [la documentación](./README.md).

## Documentación

- [Documentos de escena](./scene-document.md) — el esquema TOML y lo que garantiza la envoltura
- [Plugins](./plugins.md) — el manifiesto, el contrato y las reglas del despachador
- [CLI](./cli.md) — cada subcomando y cada código de salida
- [MCP](./mcp.md) — el protocolo a nivel de objeto con el que un cliente edita una escena
- [Arquitectura](./architecture.md) — qué puede saber cada crate
- [Verificación](./verification.md) — por qué existen las imágenes fijas y las comparaciones de píxeles

midori toma su nombre de **Midori Saiba** (才羽ミドリ), del Millennium Game Development
Department de *Blue Archive* — el club que el proyecto hermano aris ya representa. Si aris
es lo que hace que un mundo exista, midori es lo que lo dibuja, y pasa la pluma a quien
quiera dibujar el suyo.

## Licencia

SySL 1.0 — véase [LICENSE](../../LICENSE).
