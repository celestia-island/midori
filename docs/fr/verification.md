# Vérification

Le dépôt se vérifie lui-même en deux moitiés. La porte est la moitié rapide : formatage,
clippy, tests unitaires, la vérification de licence et l'auto-test de chaque outil
sous `tools/`. Rien n'y exécute le binaire. La passe de vérification est la moitié
lente :
`tools/verify.py` tient 166 voies (quatre dans un navigateur) qui exécutent le vrai binaire, et imprime ce que
chacune a dit et combien de temps elle a pris.

Le partage existe parce que les deux moitiés voient des choses différentes.

## Ce qu'un test unitaire peut voir, et ce que seul un pixel peut voir

Les tests unitaires d'ici tournent sans moteur de rendu : un `World` Bevy nu, ou
une application avancée à la main. Cela suffit pour le répartiteur, les règles
d'enveloppe et le `mount` d'un greffon, et cela ne peut pas voir ce qui suit, dont
tout est arrivé :

- un blocage mutuel à la première image, parce qu'un système tenait le verrou d'un
  flux standard pendant que le journaliseur de Bevy essayait d'écrire depuis un
  autre thread ;
- un nœud d'UI monté correctement et jamais disposé, parce que sa racine avait un
  parent que Bevy ne traite pas comme une racine d'UI ;
- une capture d'écran prise avant que le pipeline de rendu ait fini de compiler,
  qui est l'image d'une partie de la scène.

Aucun de ces points n'est une assertion sur une structure de données ; chacun est
une assertion sur des pixels, et chacun a donc besoin d'une voie qui rend et qui
regarde. La réciproque tient aussi : un pixel ne peut pas vous dire si un handle de ressource
a été libéré, et un test unitaire le peut. Le travail des voies est la
partie qu'un test unitaire ne peut pas atteindre.

## Images fixes

Une **image fixe** est une image produite par le vrai binaire, vérifiée contre une
spécification à côté de la scène : `scenes/hello.toml` est vérifiée contre
`scenes/hello.still.toml`. `tools/still.py` la rend (sous `xvfb-run` quand il n'y a
pas d'affichage) et `tools/check_still.py` lit le PNG. Une spécification dit :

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

`size` est facultatif et affirme les dimensions exactes de l'image. Une entrée
`[[samples]]` affirme qu'un pixel est (proche de) une couleur ; une entrée
`[[counts]]` affirme qu'une couleur couvre au moins `at_least` pixels,
facultativement au plus `at_most`. Les couleurs se comparent canal par canal avec
une tolérance de 6 sur 255, parce que la rastérisation et l'anticrénelage du texte
déplacent un canal d'une unité ou deux. Une spécification qui n'énonce aucune
attente est refusée plutôt qu'acceptée : une vérification qui ne peut pas échouer ne
garde rien.

Une image fixe n'est pas capturée à une image précise. Rien de ce qui a besoin d'un
pipeline n'est dessiné avant que le pipeline soit compilé, et un rastériseur
logiciel y prend son temps : une capture forcée à un numéro d'image a été mesurée
incomplète à chaque image de 6 à 15 lors de certaines exécutions. Le binaire attend
donc que le moteur de rendu n'ait plus rien à compiler, et `--frames` dit seulement
« pas avant cette image ».

## Planches

Une **planche** place la scène à des instants nommés et la tient contre des images
de référence — `tools/board.py`, spécification `*.board.toml`. C'est le format pour
les scènes qui bougent, et pour la comparaison avec un autre moteur de rendu.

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

`moments` est obligatoire et non vide. `[[moves]]` affirme qu'au moins N pixels
changent entre deux de ces instants à l'intérieur d'un rectangle et rien en dehors ;
`[[silhouette]]` compare le contour éclairé à un PNG de référence par intersection
sur union ; `[[patches]]` compare la couleur moyenne d'un rectangle à une référence ;
et `[[agreement]]` est le plus strict — chaque pixel à l'intérieur d'une fenêtre
contre celui de la référence, en différence absolue moyenne et en la plus faible des
trois corrélations de canal. Un pixel est *éclairé* quand il diffère du noir de plus
que `lit` (8 par défaut). La référence est comparée telle quelle ; rien n'est mis à
l'échelle ni décalé pour la faire tenir. Les rectangles `chrome` marquent les parties
d'une référence qui sont du mobilier de page plutôt que la scène, et sont exclus.
Une spécification qui n'énonce aucune attente est refusée.

## Une vérification doit pouvoir échouer

Chaque outil de ligne de commande sous `tools/` a un `--selftest`, et la porte les
exécute tous. Un auto-test vérifie le jugement de l'outil sur des entrées dont la
réponse est connue : une spécification d'image fixe à la mauvaise taille doit
échouer, une tolérance de 3000 doit être refusée comme inutilisable, une planche sans
section doit être refusée. Sans cela, un outil qui passerait silencieusement tout
ressemblerait exactement à une porte verte.

Les voies tiennent la même règle sous une autre forme : il faut montrer que la
vérification mord. `tools/determinism.py` exécute une scène deux fois et compare les
traces octet par octet, puis exécute une scène *modifiée* et exige que la
comparaison diffère — sans quoi la première comparaison ne comparait rien à rien.
`scenes/bench/two.toml` existe pour la même raison : deux modèles de deux couleurs à
deux positions. Un greffon qui perd la translation que la scène lui a donnée les
fait se chevaucher et l'un des deux comptes de l'image fixe tombe à zéro ; une scène
à un seul modèle ne peut pas voir ce défaut du tout.

Le même raisonnement a produit `tools/scenes_validate.py`, qui exécute `midori
validate` sur chaque `{scenes,packages/midori-web/scenes}/**/*.toml` qui est un document de scène, parce qu'une
scène que rien ne lit peut pourrir sur place. Il saute `*.still.toml`,
`*.board.toml`, `*.av.toml`, `*.session.toml` et `*.film.toml` par leur nom : ce
sont des documents *à côté* d'une scène.

## Le corpus de parité

Les comparaisons contre three.js et contre le panneau d'affichage d'un client sont
la preuve la plus précise du dépôt, et le corpus dont elles ont besoin n'est pas
dans l'arbre publié, parce qu'une partie est des données de production tirées de la
base d'un client et que le reste est des centaines de mégaoctets de charge binaire.

`tools/parity_corpus.py` est le chemin du retour. `--status` rapporte chaque
répertoire déplacé comme présent, partiel ou absent, avec ce qui manque ;
`--restore` recopie les fichiers archivés après avoir vérifié chaque empreinte
contre le manifeste de l'archive, et refuse toute la restauration si l'arbre tient
déjà un fichier aux autres octets ; `--archive <dir>` nomme l'archive.
`tools/verify.py` garde chaque voie qui a besoin du corpus et imprime une voie dont
le document de scène a disparu comme SKIPPED, en nommant le chemin manquant et
cette commande — une voie qui aurait discrètement disparu ne garderait rien tandis
que le résumé lirait encore « toutes les voies ont passé ».

Voir aussi : [la ligne de commande](cli.md) · [architecture](architecture.md)
