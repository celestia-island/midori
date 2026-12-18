# La ligne de commande

Le binaire est `midori`. Il analyse les arguments dans `packages/midori-cli/src/main.rs`
et fait tout le reste dans `packages/midori-cli/src/lib.rs`, où il est testable sans
affichage.
Les onze sous-commandes se répartissent en quatre groupes.

Quelles commandes ont besoin de quoi, dit sans détour. `validate`, `plugins`,
`timebase`, `physics`, `play` et `pack` n'ont besoin ni d'un affichage ni d'un
GPU : ils lisent le document, mélangent des échantillons ou avancent une
simulation. `render`, `profile` et `frames` ont besoin d'un GPU mais d'aucun
serveur d'affichage, parce qu'ils dessinent dans une texture au lieu d'une
fenêtre. `run` et `edit` ont besoin d'un affichage, parce qu'une fenêtre est ce
qu'ils sont.

## Inspecter

### `validate <scene>`

Analyse le document, applique les règles d'enveloppe et les vérifications propres à
chaque greffon, imprime chaque nœud à côté du greffon qui l'a interprété, puis
`N issue(s)`. Les avertissements s'impriment avec un `!` en tête et ne changent
jamais le code de sortie. Sortie 1 dès qu'il y a un problème.

### `plugins`

Imprime `8 plugin(s)`, puis une ligne par genre : le genre, le greffon
propriétaire, et le résumé tiré du manifeste de ce greffon.

### `timebase [--seconds N] [--fps N] [--sample-rate N] [--jitter S] [--verbose]`

Mesure la cadence vidéo contre l'horloge audio et imprime le rapport image par
image. `--jitter` fait arriver des images en retard, en rafale, pour que le
cadenceur ait quelque chose à corriger. Défauts : 30 secondes, 30 images par
seconde, 48 000 Hz, aucun jitter. Pas de fenêtre, pas de carte son, pas de GPU.

## Rendre

### `render <scene> --out <path.png>`

La voie des images fixes. La caméra dessine dans une texture et les pixels
reviennent par le chemin de capture d'écran du moteur de rendu, si bien qu'aucun
serveur d'affichage n'intervient. Options : `--frames N` (pas avant cette image —
la capture attend aussi que plus rien ne reste à compiler), `--views N` (de 1 à
64, en écrivant `<name>-1.png` et ainsi de suite), `--timeout S` (60 par défaut,
compté depuis la requête), `--at S` (épingle l'horloge de scène à cette seconde),
et `--target <id>` (lit l'image de cette entrée `[[cameras]]` au lieu de celle de
la caméra principale). Seul `.png` est écrit ; une autre extension est refusée
avant que rien ne soit créé.

### `profile <scene> --out <csv>`

Une voie d'image fixe avec une autre fin : la même application sans affichage,
pilotée par ce programme, mesurée pas à pas. `--frames N` (300 par défaut),
`--timeout S` (300 par défaut), `--at S`, `--gpu-sync` (attendre que la file du
GPU termine chaque image mesurée) et `--breakdown` (noter chaque ordonnancement
principal séparément). Le CSV a une ligne par image, si bien que le résumé peut
être recalculé ailleurs.

### `frames <scene> --out <dir>`

Écrit `frame-00001.png` et au-delà, une par image, l'horloge épinglée à l'instant
de chaque image, plus `sound.wav` mixé pour la même durée. `--seconds` (2 par
défaut), `--fps` (12 par défaut), et `--encode <path>` pour que ffmpeg les
réunisse. Sans affichage ; le plafond est de 10 000 images.

## Piloter

### `run <scene>`

Affiche la scène dans une fenêtre. Avec `edit`, l'une des deux commandes qui ont
besoin d'un affichage.
`--screenshot <path>` prend une image fixe une fois la scène stabilisée et sort ;
`--frames`, `--views`, `--timeout` et `--at` fonctionnent comme pour `render`.
`--resize WxH` redimensionne la fenêtre après le montage et avant la capture, ce
qui exerce le chemin de redimensionnement à l'exécution qu'un document qui se
contente de déclarer sa taille n'emprunte jamais ; il exige `--screenshot` et est
incompatible avec `--watch`. `--watch` relit le fichier toutes les cinquante
millisecondes et affiche le nouveau document, en gardant l'ancien quand les
greffons le refusent. `--serve-mcp` sert la surface d'outils sur l'entrée et la
sortie standard ; `--capture-dir <dir>` écrit des images `frame-<n>.png` et un
`edits.jsonl` à côté pendant qu'il sert ou qu'il surveille.

### `edit <scene>`

Ouvre la scène avec un panneau egui à côté. Chaque changement que fait le panneau
est le même appel `object.update` qu'un agent fait, contre une révision attendue.
A besoin d'un affichage lui aussi. `--screenshot`, `--frames`, `--timeout` et
`--at` comme plus haut ; `--set node.axis=value` applique une modification avant la
première image.

### `play <scene> --audio <path.wav>`

Mixe les sons de la scène en un seul WAV et avance l'horloge du nombre
d'échantillons que ce fichier prend réellement, bloc par bloc, exactement comme le ferait un rappel
de périphérique. Imprime ensuite le compte image par image de l'écart entre chaque
image vidéo et le son. `--seconds` (30), `--fps` (30), `--sample-rate`
(48 000), `--channels` (de 1 à 8, 1 par défaut), `--frames <csv>` pour le tableau
image par image. Pas de carte son, pas de fenêtre. Sortie 1 quand l'exécution ne
passe pas ses propres vérifications de synchronisation.

### `physics <scene> --out <csv>`

Fait tourner la physique de la scène pendant `--steps` pas (10 000 par défaut) et
écrit une ligne par nœud et par pas. Pas de moteur de rendu, pas d'affichage :
c'est la voie dans laquelle l'affirmation de déterminisme est vérifiée.

## Composer

### `pack <scene> --out <dir>`

Rassemble les fichiers que le document nomme dans un paquet : les octets, adressés
par contenu sous `files/`, un `scene.toml` cuit dans lequel chaque clé à valeur de
fichier nomme la copie empaquetée, et un manifeste `pack.toml`. Quelles clés sont
des fichiers est la réponse des greffons, pas de cette commande — aucun genre n'est
nommé ici. `--check` vérifie un paquet contre la scène au lieu d'en écrire un, et
sort en 1 en cas de désaccord.

## Codes de sortie

| Code | Sens |
| --- | --- |
| 0 | La commande a fait son travail. |
| 1 | La scène est fausse : TOML invalide, une règle d'enveloppe cassée, un genre qu'aucun greffon ne possède, un paquet qui ne correspond pas. |
| 2 | L'outil n'a pas pu faire son travail : un argument invalide, un fichier illisible, une image fixe non enregistrée. |
| 3 | Une capture d'écran a été demandée et jamais prise avant son délai. |
| 4 | Une ressource de la scène n'a pas pu être chargée, si bien que l'image fixe aurait été la scène sans elle. |

`render`, `profile`, `physics`, `frames`, `pack` et `run` font la vérification que
`validate` fait, sur les mêmes fichiers, avant de faire quoi que ce soit : une
scène qui y échoue sort en 1 avant qu'une fenêtre s'ouvre ou qu'une image soit
dessinée. `play` la fait à l'intérieur du mix. `edit` ouvre le document tel qu'il
est, et c'est ce qui le rend utile pour en corriger un. Les arguments invalides
sont ceux de clap, et clap sort en 2.

Voir aussi : [documents de scène](scene-document.md) · [MCP](mcp.md)
