# Architecture

L'espace de travail est une pile de crates avec un seul sens de connaissance.
Chaque couche peut connaître les couches en dessous d'elle et rien au-dessus.

## Ce que chaque crate peut savoir

| Crate | Possède | Ne doit pas |
| --- | --- | --- |
| `midori-scene` | L'enveloppe : schéma, id, fenêtre, caméra, nœuds | Connaître un genre ; s'appuyer sur Bevy |
| `midori-plugin` | Manifeste, registre, `ScenePlugin`, répartiteur | Nommer un genre officiel |
| `midori-engine` | Le câblage Bevy : montage, caméras, le rapport | Contenir de la logique propre à un genre |
| `midori-cli` | L'analyse des arguments et les codes de sortie ; la logique dans `src/lib.rs` | Posséder le comportement de rendu |
| `midori-mcp` | Les verbes et l'adaptateur de flux | Connaître les images ou les fenêtres |
| `midori-audio` | L'horloge audio maîtresse et le cadenceur vidéo | S'appuyer sur un périphérique |
| `packages/*` | Les genres officiels | S'appuyer sur le moteur, la CLI, le crate de scène, ou les uns sur les autres |

`midori-scene` s'appuie sur `serde`, `thiserror` et `toml` et sur rien d'autre.
C'est pourquoi l'enveloppe peut être analysée et vérifiée n'importe où — un script
de construction, une chaîne de contenu, un navigateur — et pourquoi « une scène est
un document de configuration » est une propriété du graphe de crates et non une
aspiration.

`packages/*` s'appuient sur `midori-plugin` et Bevy, plus les crates sur lesquels
les types de configuration du contrat sont bâtis. Les tests du crate racine lisent
le manifeste de chaque greffon avec un analyseur TOML et échouent sur tout ce qui
sort de cette liste, si bien qu'un greffon qui veut atteindre le moteur est un test
rouge plutôt qu'un commentaire de relecture.

Le crate racine réexporte les couches et assemble le registre officiel dans
`official_plugins()`. C'est la seule dépendance dont une application a besoin.

## Pourquoi le moteur ne tient aucun genre

Le moteur lit un document, monte chaque nœud par le greffon qui possède son genre,
engendre une caméra et rapporte ce qui a mal tourné. Il ne regarde jamais la
`config` d'un nœud, et il ne nomme aucun genre.

C'est imposé, et pas seulement voulu. Un test du crate racine balaie les sources de
`midori-scene`, `midori-plugin` et `midori-engine` à la recherche d'un littéral de
chaîne commençant un espace de noms connu (`"ui.`, `"light.` …) et échoue si l'un
apparaît. Le balayeur lit vraiment du Rust — chaînes ordinaires et brutes,
caractères, commentaires de bloc imbriqués — si bien qu'un littéral caché dans un
commentaire ou coupé sur plusieurs lignes est quand même trouvé, et qu'un fichier
qu'il ne peut pas lire est lui-même un échec. Un second test affirme exactement le
tableau genre-et-propriétaire du registre, y compris que chaque genre a un seul
propriétaire, si bien qu'ajouter un genre sans greffon est rouge aussi.

La raison n'est pas la pureté. Chaque capacité qui vit dans le moteur est une
capacité qu'un greffon tiers ne peut pas remplacer, et le second chemin de rendu
qu'un cas particulier crée est celui qui dérive. Le travail du moteur est la partie
qui est identique pour chaque genre : l'enveloppe, le rattachement, la caméra et le
rapport.

## Le pipeline, du document aux entités

1. `midori-scene` analyse le TOML et vérifie l'enveloppe : schéma, ids, genres,
   transformations finies, les nombres de la caméra. `midori validate` rapporte
   ces vérifications et celles de chaque greffon.
2. `midori-engine::mount_into_world` engendre une racine de scène portant son
   propre `Transform` et sa propre `Visibility`, parce qu'un sprite propage sa
   transformation à son parent et que Bevy avertit sur un parent qui n'en a pas ;
   puis `midori-plugin::mount_nodes` parcourt l'arbre.
3. Pour chaque nœud, le répartiteur trouve le greffon qui possède son genre, lit le
   `space` du genre, et décide du rattachement : `ChildOf` pour un nœud monde ou
   pour un nœud d'interface à l'intérieur d'une interface ; un engendrement nu pour
   un nœud d'interface dont le parent n'en est pas un ; un refus pour un nœud monde
   à l'intérieur d'une interface.
4. Il engendre l'entité du nœud avec `SceneNodeRef` (id, genre, greffon
   propriétaire) et `SceneParent` (là où le document l'a écrit), et insère le
   `Transform` — celui déclaré, ou l'identité pour un nœud monde.
5. Il appelle le `mount` du greffon avec le nœud et un `MountCtx`. Le greffon
   ajoute des composants et peut engendrer des enfants ; à moins qu'il ne prenne la
   main sur le montage des enfants, ses enfants de scène sont montés de la même
   façon une fois qu'il a rendu la main.
6. Les erreurs sont rassemblées plutôt que levées. Un nœud refusé emporte son
   sous-arbre avec lui, les frères continuent, et le rapport atteint `SceneReport`
   — ce que `validate` imprime et ce à partir de quoi le code de sortie d'une image
   fixe est décidé.

Une scène affichée pendant qu'elle est éditée n'est pas rapiécée vers le nouveau
document. `reconcile_into_world` parcourt ensemble l'arbre affiché et le nouveau et
ne change que ce que la modification a changé : un sous-arbre intact est laissé
tranquille, un nœud qui a bougé voit sa transformation écrite, un nœud dont la
config a changé est offert à son greffon pour un `refresh` sur place, et tout le
reste est démonté puis monté de nouveau.

## Deux horloges

Deux ressources d'horloge vivent dans le contrat, parce que deux greffons peuvent en
avoir besoin tous les deux et que les greffons ne peuvent pas s'appuyer l'un sur
l'autre.

`SceneClock::seconds` est le temps de scène. `SceneFrame::number` est un compte
d'images rendues. Les deux sont avancés par l'application qui affiche la scène : la
voie fenêtrée avance l'horloge du delta de chaque image, et le compteur d'images
d'exactement un ; une voie d'image fixe pose les deux — `--at 3` est la
seconde trois, convertie en numéro d'image par le `frame_rate` du document — et les
gèle.

**Tout ce qui décide de l'aspect d'une scène à un instant lit l'horloge de scène.**
Les pistes d'animation, une caméra en orbite, le mouvement d'un champ de
particules : tous interrogent `SceneClock`, et c'est pourquoi `render --at 2` donne
l'image de la seconde deux quel que soit le nombre d'images dont le rastériseur
logiciel a eu besoin pour y arriver, et pourquoi deux exécutions de la même scène se
comparent.

**Tout ce qui mesure cette machine lit le temps réel.** `Time::delta_secs()` est
l'écart entre deux images sur cet hôte, et le budget de particules en est calculé,
parce que le budget est une question sur la machine et non sur la scène. Le
profileur d'images chronomètre les images avec une horloge réelle pour la même
raison. Un greffon qui lit les deux est un choix de conception et non un bug —
`midori-particles` le fait, une moitié pour chaque question — mais laquelle est
laquelle est écrite au site d'appel.

Voir aussi : [greffons](plugins.md) · [vérification](verification.md)
