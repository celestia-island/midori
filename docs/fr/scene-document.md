# Documents de scène

Une scène tient en un document TOML. `midori-scene` possède l'enveloppe : le numéro
de schéma, l'id de la scène, une fenêtre facultative, une caméra, des caméras hors
écran et un arbre de nœuds. Ce qu'un nœud *signifie* appartient au greffon qui
possède son genre.

## Le document

Exactement six clés racine ; toute autre est une erreur d'analyse qui les nomme.
`schema` et `id` sont obligatoires, le reste vaut absent ou vide par défaut. `id`
est un slug (`^[a-z0-9][a-z0-9-]*$`). `window` dit comment la fenêtre est créée,
`camera` comment la scène est regardée, `cameras` nomme des vues hors écran, et
`nodes` porte les racines. Un tableau `nodes` vide est un problème plutôt qu'une
scène valide — sauf si la caméra déclare un ciel, qui fait une image à lui seul.

`schema` doit valoir `1`. Toute autre valeur est refusée avec `unsupported schema 2
(this engine speaks schema 1)` : le numéro est un fil-piège de compatibilité
ascendante, si bien qu'un vieux moteur refuse un document plus récent au lieu
d'ignorer des clés qu'il ne comprend pas.

## L'enveloppe de nœud

```toml
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
```

Seuls `id`, `kind`, `transform`, `config` et `children` sont admis. Une sixième
clé fait échouer l'analyse avec `unknown field … expected one of …`, si bien qu'une
faute de frappe ne peut jamais être prise pour de la configuration de greffon, et
que la configuration de greffon ne peut jamais masquer une clé d'enveloppe.
`config` parvient au greffon exactement telle qu'elle est écrite. `id` est unique
dans tout l'arbre ; `kind` exige au moins deux segments de slug séparés par des
points, et l'espace de noms tient les genres de deux greffons à l'écart.

## Transform

`x`, `y` et `z` valent `0.0` par défaut. `rotate` est une rotation d'Euler x-y-z
intrinsèque en radians, `[0, 0, 0]` par défaut ; `scale` est une taille non
uniforme, `[1, 1, 1]` par défaut, où zéro et les valeurs négatives sont légaux
parce qu'ils décrivent une géométrie cachée et une géométrie en miroir. L'un comme
l'autre sont omis de la forme sérialisée quand ils sont par défaut, si bien qu'un
document plus ancien fait un aller-retour sans changement.
Un nœud monde reçoit toujours un `Transform`, déclaré ou non : une entité qui n'en
a pas est hors de la hiérarchie de transformation, la propagation s'arrête donc à
elle, tout ce qui se trouve dessous garde une transformation globale nulle et se
dessine à l'origine, et rien n'écrit un mot dans les journaux. Les nœuds
d'interface sont l'inverse : c'est l'UI de Bevy qui les positionne, si bien qu'un
`transform` écrit sur l'un d'eux est refusé plutôt qu'ignoré en silence.

## Fenêtre et caméra

Dans `[window]`, `title` vaut l'id de la scène par défaut, `width` et `height`
valent 1280 par 720 pixels logiques (tous deux positifs), `resizable` vaut vrai, et
`background` vaut la couleur d'effacement de Bevy sous forme de chaîne
hexadécimale. `frame_rate` vaut 60 par défaut et ne cadence pas une scène en
cours : il convertit les secondes de la scène en numéro d'image, que lisent les
pistes cadencées à l'image. `[camera]` absent veut dire une scène plate.

| Champ | Défaut | Signification |
| --- | --- | --- |
| `mode` | `"2d"` | `"2d"` ou `"3d"`. |
| `fov` | `45.0` | Champ de vision vertical, en degrés, `0..180`. |
| `position`, `look_at` | `[0,0,0]` | Une caméra 3D ne peut pas regarder le point où elle se tient. |
| `tonemapping`, `exposure` | absents | Aucune courbe ; l'exposition de la caméra physique de Bevy. |
| `lights` | `"default"` | `"scene"` place chaque lampe, si bien que le moteur n'en ajoute aucune. |
| `projection`, `orbit` | perspective, absent | Les deux sont expliqués plus bas. |
| `fog`, `skybox` | absents | Brouillard de distance ; un ciel derrière tout. |

`lights = "default"` ajoute un soleil de 1 500 lux et un appoint de 80 unités à
une scène 3D ; `"scene"` n'ajoute ni l'un ni l'autre et vide l'emplacement ambiant
global de Bevy, qui est celui que lit le shader. La forme orthographique fixe la
hauteur et laisse la largeur suivre le rapport d'aspect, `near` et `far` valant
`0.1` et `100.0` par défaut. La forme orbitale déplace la caméra à partir de
l'horloge de scène, si bien que `render --at 2` est l'image de la deuxième
seconde ; `phase_degrees` vaut `0.0` par défaut. Le chemin orbital est
`(r·sinθ, r·sinθ, r·cosθ)` : x et y prennent tous deux le sinus, ce qui donne un
cercle dans le plan `x = y`, et non un anneau de distance constante. La bizarrerie
est reproduite à dessein — c'est ce que dessinent les exemples three.js que l'on
mesure.

```toml
projection = { kind = "orthographic", frustum_height = 50.0 }

[camera.orbit]
radius = 5.0
degrees_per_second = 6.0
```

## Caméras hors écran et ressources

`[[cameras]]` monte des caméras qui dessinent le même monde dans des images
nommées au lieu de la fenêtre. L'id est un slug, unique parmi les entrées ; `mode`
vaut 3D par défaut et une caméra hors écran 2D est refusée ; `fov` vaut 45 par
défaut et `width` et `height` 256. Le brouillard, le mappage tonal et l'exposition
viennent de la caméra principale, sauf si l'entrée dit les siens. `layers` nomme
facultativement de 1 à 16 couches de rendu dans `0..=15`, et
`render --target side` lit l'image de cette entrée à la taille propre de cette
entrée.

Un chemin dans la `config` d'un nœud — un modèle, une police, un son — est relatif
au répertoire qui contient le document de scène, et non au répertoire de travail.
Le serveur de ressources refuse un chemin absolu hors de cette racine, si bien
qu'une scène ne peut pas sortir de son propre répertoire. `midori pack` copie les
fichiers qu'un document nomme à côté d'une copie cuite de ce document, pour une
machine qui n'a pas le répertoire de l'auteur.

## Un exemple complet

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

Les deux cubes sont là où `[nodes.transform]` les place, et `lights = "scene"`
laisse le monde éclairé par rien que le moteur ait ajouté. Quels genres
existent, et quelles clés de `config` veulent dire quelque chose, c'est au
[chapitre des greffons](plugins.md) de le dire.

Voir aussi : [greffons](plugins.md) · [la ligne de commande](cli.md)
