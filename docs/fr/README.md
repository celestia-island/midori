<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>Un moteur de scène : les scènes sont des fichiers de configuration, les greffons les interprètent, Bevy les dessine</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · [한국어](../ko/README.md) · **Français** · [Español](../es/README.md) · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

Une scène tient en un seul document TOML. Elle nomme des nœuds ; chaque nœud
dit de quel genre de chose il s'agit ; le greffon qui possède ce genre lit la
configuration écrite sur le nœud et la dessine avec [Bevy](https://bevyengine.org/).
Le moteur lit l'enveloppe, trouve le greffon et lui remet le nœud — il n'apprend
jamais ce qu'est un modèle, une lampe ou une étiquette de texte.

Ajouter une capacité ne veut donc pas dire modifier le moteur. Cela veut dire
ajouter un greffon : un manifeste qui déclare les genres de nœuds qu'il interprète,
et un type qui lit ces nœuds. Les fonctionnalités officielles sont des greffons
elles aussi ; le moteur n'a aucun cas particulier.

## Une scène, en entier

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
  text = "Rien ici n'a été disposé en Rust."
  size = 48
  color = "#e6edf3"
```

Les clés d'enveloppe d'un nœud sont exactement `id`, `kind`, `transform` et `config`
(plus `children`). Tout le reste est rejeté, si bien qu'une faute de frappe ne peut
jamais être prise pour de la configuration de greffon — et la configuration de
greffon ne peut jamais masquer l'enveloppe.

## Ce qui est livré

| Couche | Crates |
| --- | --- |
| Contrat | `midori-scene` (l'enveloppe du document), `midori-plugin` (manifeste, registre, répartiteur) |
| Exécution | `midori-engine` (câblage Bevy), `midori-cli` (le binaire `midori`), `midori-audio` (horloge audio), `midori-mcp` (protocole au niveau objet) |
| Greffons officiels | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

Huit greffons interprètent vingt-deux genres de nœuds : `ui.node`, `ui.text`,
`shape.rect`, `model.gltf`, les huit genres `light.*`, `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm`,
`sound.wav`, `sound.bus`, `physics.world`, `physics.body` et `particles.field`.

## Démarrage rapide

```bash
cargo run -- validate scenes/hello.toml               # analyser, sans fenêtre
cargo run -- plugins                                  # les genres et leur greffon
cargo run -- run scenes/hello.toml                    # ouvre et pilote en fenêtre
cargo run -- render scenes/hello.toml --out hello.png # image fixe, aucun serveur
```

`render` dessine dans une texture au lieu d'une fenêtre : il n'a donc besoin ni de
serveur d'affichage ni de surface Vulkan. Les scènes sous `scenes/` sont les
exemples ; celles qui voisinent un `*.still.toml` sont celles dont les voies de test
vérifient chaque pixel.

## État

Le moteur, le contrat de greffon et les greffons officiels fonctionnent : les scènes
d'exemple se rendent, un client MCP peut modifier une scène en cours objet par objet,
l'horloge audio cadence les images à partir d'échantillons réels, les pistes
d'animation sont pilotées par les secondes de la scène et non par le temps réel, et
la voie physique est reproductible au bit près d'une exécution à l'autre.

Ce qui n'existe pas encore, dit sans détour : il n'y a pas de chargement de greffons
tiers à l'exécution (l'ensemble officiel est compilé dans le binaire) ; `midori-mcp`
est indépendant du transport — le binaire le sert sur l'entrée et la sortie standard,
et tout autre transport revient à l'hôte ; et le calcul GPU par paliers est arrêté
plutôt que livré. La liste complète est dans [la documentation](./README.md).

## Documentation

- [Documents de scène](./scene-document.md) — le schéma TOML et ce que garantit l'enveloppe
- [Greffons](./plugins.md) — le manifeste, le contrat et les règles du répartiteur
- [CLI](./cli.md) — chaque sous-commande et chaque code de sortie
- [MCP](./mcp.md) — le protocole au niveau objet par lequel un client modifie une scène
- [Architecture](./architecture.md) — ce que chaque crate a le droit de savoir
- [Vérification](./verification.md) — pourquoi les images fixes et les comparaisons de pixels existent

midori tire son nom de **Midori Saiba** (才羽ミドリ) du Millennium Game
Development Department de *Blue Archive* — le club que le projet frère aris
représente déjà. Si aris est ce qui fait exister un monde, midori est ce qui le
dessine, et tend la plume à qui veut dessiner le sien.

## Licence

SySL 1.0 — voir [LICENSE](../../LICENSE).
