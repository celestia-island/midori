# Greffons

Un greffon est l'interprète d'une partie de la configuration fixe de la scène. Il
livre un manifeste qui nomme les genres de nœuds qu'il possède, et le moteur lui
remet chaque nœud de ces genres, configuration brute comprise. Ajouter une
capacité, c'est ajouter un greffon ; le moteur ne change pas.

## Le manifeste

Le fichier est `akivili.plugin.toml`, un manifeste de greffon akivili au schéma 1,
et les règles sont celles d'akivili : `schema` doit valoir `1`, `id` correspond à
`^[a-z0-9][a-z0-9-]*$` et est unique dans un registre, `version` est du SemVer,
`provider` ne doit pas être vide, et les clés de locale de `title_i18n` et de
`description_i18n` non plus. Les clés que ce crate ne type pas — les
`[[resources]]`, `[[agents]]` et `capabilities` propres à akivili — sont gardées
telles quelles plutôt que rejetées, si bien que le manifeste reste chargeable par
un hôte akivili.

Ce que midori ajoute, c'est une section :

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

Une déclaration de genre porte trois champs. `kind` est le nom qu'écrit un nœud de
scène et exige au moins deux segments de slug séparés par des points ; `summary`
est une phrase pour les listages et ne doit pas être vide ; `space` vaut `world`
ou `interface` et vaut `world` par défaut. La section doit nommer au moins un
genre, un genre ne peut pas apparaître deux fois dans un même manifeste, et deux
greffons ne peuvent pas revendiquer un même genre.

`form` est un vocabulaire fermé à une seule entrée : `"scene.native"`, un greffon
compilé dans le binaire. `"wasm.component"` est la forme dynamique d'akivili et
est refusée avec une explication — c'est le chemin prévu, pas un chemin pris en
charge.

## Le contrat

`ScenePlugin` a deux méthodes obligatoires et cinq avec un corps par défaut.

| Méthode | Ce qu'elle fait |
| --- | --- |
| `manifest` | Le manifeste qui nomme les genres que le greffon possède. |
| `mount` | Dessine un nœud d'un genre possédé ; le refuse avec une `MountError`. |
| `refresh` | Applique une `config` modifiée au nœud sur lequel elle se tient, ou demande à être monté de nouveau. |
| `build` | Ajoute les systèmes d'exécution du greffon, une fois, avant que la scène soit montée. |
| `files` | Les paires `(config key, path)` du nœud, pour une chaîne de contenu. |
| `owns` | Si le greffon possède un genre, d'après son manifeste. |
| `title` | Le titre du greffon pour une locale, avec repli sur sa description puis sur son id. |

`mount` s'exécute une fois par nœud d'un genre que le greffon possède. Le greffon
lit la `config` du nœud — en refusant le nœud avec une `MountError` quand elle est
fausse — ajoute des composants par `MountCtx::insert`, et peut engendrer ses
propres entités sous le nœud avec `MountCtx::with_children`. Un greffon qui
n'appelle jamais `mount_children` se fait monter les enfants de scène du nœud
comme enfants de l'entité du nœud ; un greffon qui l'appelle prend la main, et ce
qu'il a monté est tout ce qui est monté.

`refresh` s'exécute quand une scène affichée pendant qu'elle est éditée a un nœud
dont la `config` a changé. Le nœud garde son entité, sa transformation et ses
enfants ; le greffon remplace ce qu'il y avait mis et renvoie `Refreshed::Applied`,
ou dit `NeedsMount` et le nœud est monté de nouveau. Le défaut est `NeedsMount` :
toujours juste, seulement moins stable.

`files` renvoie les chemins exactement tels qu'écrits, relatifs au répertoire
propre de la scène. Tout ce qu'un greffon engendre doit pendre sous l'entité du
nœud : une scène affichée pendant qu'elle est éditée est démontée et montée de
nouveau après chaque changement, et ce qui sort est l'entité du nœud et tout ce
qui se trouve dessous, si bien qu'une entité engendrée en liberté dans le monde
survivrait à son nœud. Un état qui n'est pas une entité — une voix, un handle, une
entrée dans une ressource — est à libérer par le greffon quand son nœud s'en va,
par `RemovedComponents<SceneNodeRef>`.

## Les deux espaces

Un genre déclare un `space`, et l'espace seul décide comment le répartiteur
rattache un nœud à son parent.

| nœud | parent | rattaché avec |
| --- | --- | --- |
| monde | monde, ou la racine de scène | `ChildOf` — il hérite de la transformation |
| interface | interface | `ChildOf` — un arbre d'UI dans un arbre d'UI |
| interface | monde, ou la racine de scène | rien : monté comme racine d'UI |
| monde | interface | refusé |

La troisième ligne est ce que Bevy exige d'un arbre d'UI : sa racine est un `Node`
sans parent, et un `Node` sous autre chose n'est jamais disposé. Le répartiteur
remonte un tel nœud au sommet et note où il était écrit dans `SceneParent`. La
quatrième ligne est refusée parce qu'un nœud d'interface n'a pas de transformation
pour placer un enfant ; un `transform` écrit sur l'un d'eux est refusé pour la
même raison.

Un nœud refusé n'interrompt pas la scène : l'erreur est notée, le nœud et tout ce
qui est écrit dessous sont laissés de côté, et le montage continue avec les
frères — si bien qu'un auteur voit chaque problème en une seule passe, et que
chaque message dit quelle part du document il emporte avec lui.

## La transformation appartient au répartiteur

Le répartiteur écrit `[nodes.transform]` sur l'entité du nœud, et l'identité quand
le document n'en écrit pas. Un greffon ne doit pas l'écraser : écrire
`Transform::from_scale(..)` sur le nœud efface sa translation, chaque modèle se
tient alors à l'origine, et l'image ressemble à « un seul d'entre eux s'est
dessiné ». L'échelle appartient à l'entité enfant qui porte la ressource ; la
translation appartient au nœud.

## Ce sur quoi un greffon peut s'appuyer

Un greffon officiel s'appuie sur `midori-plugin` et Bevy, plus les crates sur
lesquels les types de configuration du contrat sont bâtis — `serde`, `thiserror`,
et, pour le greffon physique dont le travail est de faire tourner un moteur
physique, `rapier3d`. Il ne peut pas s'appuyer sur le moteur, la CLI, le crate de
scène, ni un autre greffon. Les tests du crate racine lisent chaque
`packages/*/Cargo.toml` avec un analyseur TOML et font respecter cette liste : la
frontière est un fait plutôt qu'une convention.

## L'ensemble officiel

Huit greffons possèdent vingt-deux genres.

| Greffon | Genres | Ce qu'il interprète |
| --- | --- | --- |
| `midori-ui` | `ui.node`, `ui.text` | Des conteneurs flexbox et des suites de texte, dans l'espace d'interface. |
| `midori-shape` | `shape.rect` | Un rectangle rempli aligné sur les axes, en sprite Bevy. |
| `midori-model` | `model.gltf` | Une ressource glTF dans l'espace monde, teintée ou dessinée telle qu'elle a été conçue — et un clip d'animation du fichier joue aussi sur l'horloge de la scène. |
| `midori-light` | huit genres `light.*` | Les lampes que la scène place elle-même. |
| `midori-anim` | `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm` | Des images clés sur un axe ou sur les trois à la fois — linéaires, lissées (la spline cubique de three.js) ou discrètes ; une chronologie d'états nommés. |
| `midori-sound` | `sound.bus`, `sound.wav` | Un groupe nommé de sons ; un WAV à partir d'un instant. |
| `midori-physics` | `physics.world`, `physics.body` | La gravité et la longueur de pas ; une forme avec une masse. |
| `midori-particles` | `particles.field` | Un champ de particules qui se raréfie quand les images sont en retard. |

Les huit sont `light.ambient`, `light.directional`, `light.environment`,
`light.headlight`, `light.hemisphere`, `light.point`, `light.rect` et
`light.spot`. Seuls `ui.node` et `ui.text` déclarent `space = "interface"` ;
tout autre genre est dans l'espace monde. `midori plugins` imprime ce tableau
d'après les manifestes, et `midori validate` nomme le greffon propriétaire de
chaque nœud.

Voir aussi : [documents de scène](scene-document.md) · [ce que chaque crate a le droit de savoir](architecture.md)
