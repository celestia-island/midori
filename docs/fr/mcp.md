# Le protocole au niveau objet

`midori-mcp` est un ensemble fermé de verbes sur un document de scène. Il dit quoi
changer, pas quoi dessiner : un verbe nomme un objet, une clé ou un axe, et la
réponse nomme l'objet, la révision et l'empreinte. Rien ici ne connaît les images,
les fenêtres, les sessions ni les poignées de main, et c'est pourquoi la révision du
protocole peut avancer sans toucher aux verbes, et pourquoi un hôte peut les servir
sur n'importe quel canal.

Le seul endroit qui sait ce qu'une requête doit porter est `wire` : un message
JSON-RPC par ligne en entrée, les lignes à écrire en sortie. Il ne fait aucune
entrée-sortie de son propre chef, si bien que chaque règle y est testée sans
processus.

## La révision

```rust
pub const PROTOCOL_REVISION: &str = "2026-07-28";
```

Cette ligne dans `packages/midori-mcp/src/lib.rs` est la source unique de vérité du
protocole : passer à une révision plus récente est un changement de cette ligne et
une vérification de ce que le journal des changements dit avoir bougé. Les bancs
d'essai sous `tools/` et les spécifications de session sous `scenes/mcp/` portent la
même date dans leurs propres constantes, parce qu'ils parlent au serveur depuis
l'extérieur de celui-ci.

`2026-07-28` a rendu le protocole sans état. Il n'y a pas de poignée de main
`initialize` : chaque requête porte sa version de protocole et les capacités du
client dans `_meta`, un serveur répond à `server/discover`, et chaque résultat dit
ce qu'il est avec `resultType`. `ping` et les sessions de protocole ont disparu.

Le serveur n'en gère pas moins deux époques. Un client qui ouvre par `initialize`
est placé sur la sémantique plus ancienne, fondée sur une poignée de main, aussi
longtemps que la connexion dure ; les révisions qu'il accepte ainsi sont
`2025-11-25`, `2025-06-18`, `2025-03-26` et `2024-11-05`. Une requête portant le
`_meta` propre à la requête est servie sans état.

## Ce qu'une requête doit porter

Sur la sémantique sans état, le `params._meta` de chaque requête doit contenir :

- `io.modelcontextprotocol/protocolVersion`, la révision que parle l'appelant ;
- `io.modelcontextprotocol/clientCapabilities`, un objet, éventuellement vide.

Une requête à laquelle il manque l'un ou l'autre est rejetée avec `-32602`. Une
révision que ce serveur ne parle pas est rejetée avec `-32022`, et la réponse
nomme celles qu'il parle. `server/discover` rapporte `supportedVersions`, les
capacités (`{"tools": {}}`) et des instructions pour un modèle. `tools/list`
répond avec les onze outils avec `ttlMs` et `cacheScope` en tête du résultat, et non
dans `_meta`.

Un résultat est `structuredContent` — le JSON propre au verbe — plus le même JSON
en un bloc de texte, pour les clients qui ne lisent que du texte. Un verbe qui
refuse est un *résultat* avec `isError: true`, parce qu'un refus est au modèle de
le corriger, non au transport d'y renoncer.

## Les onze verbes

| Verbe | Intention | Refuse |
| --- | --- | --- |
| `scene.describe` | L'id, la révision, l'empreinte, le mode de caméra, le nombre d'objets, les caméras qu'elle nomme. | Rien ; lecture seule. |
| `object.get` | Un objet par id : genre, transformation, config. | Un id qu'aucun objet n'a. |
| `object.query` | Des objets par id, par genre et un champ de config ; 50 par défaut. | Un id qu'aucun objet n'a. |
| `scene.diff` | Ce qui a changé entre deux révisions. | Une révision absente de l'historique. |
| `object.spawn` | Un nouvel objet : genre, config, position. | Une révision périmée, un id déjà pris, une écriture rejetée. |
| `object.update` | Des clés de config existantes, ou des axes. | Une révision périmée, une clé qui lui manque, une opération sans effet. |
| `scene.validate` | Le document vérifié, greffons compris. | Rien ; rapport seulement. |
| `object.destroy` | Un objet, avec son sous-arbre. | Une révision périmée, un id manquant, pas de confirmation. |
| `scene.transaction` | Plusieurs opérations, toutes ou aucune. | Une révision périmée, plus de 20 opérations, une opération sans effet. |
| `scene.history` | `list`, `undo` ou `redo`. | Un pas au-delà d'une des deux extrémités de l'historique. |
| `scene.shot` | Une image de la scène telle qu'elle est : son empreinte et le fichier ; en ligne sur demande. | Une caméra que la scène ne nomme pas, une empreinte dépassée, un nom qui n'est pas un `.png` à côté de la scène, ou pas de moteur de rendu raccordé. |

Chaque outil est publié sous son nom à souligné (`scene_describe`, et non `scene.describe`), et `tools/call` accepte toujours l'ancienne orthographe à points comme alias.

`binding.attach` n'en fait pas partie. Il lui faut une source de données à
laquelle se rattacher, et le moteur n'en a pas encore, si bien que le dixième
verbe est `scene.validate` plutôt qu'un verbe qui ne fait rien.

## Prendre une image

`scene.shot` photographie la scène telle qu'elle est et ne consomme aucune
révision : la réponse porte l'empreinte de l'image (`sha256:` des propres
octets du PNG — deux moteurs qui s'accordent sur le document peuvent ne pas
s'accorder sur le pixel), la révision et l'empreinte du document qu'elle a
lues, la caméra, l'instant, la taille, et où se trouve le fichier. Par défaut
l'image elle-même reste hors de la réponse — une session qui lit une scène n'a
pas besoin de chaque image d'elle dans la transcription — et `inline: true`
l'ajoute comme `png_b64`.

`camera` nomme une entrée `[[cameras]]` ; sans elle, c'est la caméra de la
fenêtre qui est photographiée, à la taille de la fenêtre. `at` épingle
l'horloge de la scène, en secondes, exactement comme le fait `midori render
--at` : sur la même machine, la même caméra au même instant donne la même
empreinte, quoi que fasse d'autre le moteur de rendu. `expect_digest` refuse
la prise quand le document n'est plus celui que l'appelant a lu. `out_path`
nomme le fichier, un seul `.png` à côté de la scène ; sans nom, l'image se
nomme elle-même `shot-<at>.png`, si bien que deux prises d'un même instant
tombent dans un même fichier.

Une prise demande un moteur de rendu. Ce crate ne travaille que sur des
documents : celui qui ouvre la scène en raccorde un — le binaire derrière
`midori run --serve-mcp` photographie avec sa propre voie `midori render --at`,
lancée comme processus enfant sur une copie du document écrite à côté de la
scène. Sans lui, le verbe refuse plutôt que de faire semblant.

## Confirmation

`object.destroy` ne peut pas être annulé en rejouant un document, il demande donc
l'accord d'une personne. Sur la sémantique sans état, c'est le flux en deux passes
du protocole lui-même : un premier appel reçoit pour réponse
`resultType: "input_required"` et un `inputRequests.confirm` décrivant un
`elicitation/create` avec un schéma oui-ou-non, plus un `requestState` signé ; le
client refait le même appel avec la réponse dans `inputResponses.confirm` et le
`requestState` qu'on lui a donné.

Tout ce que l'appelant a écrit sous `confirm_token` est retiré avant que le verbe
le voie, et le schéma publié pour `object.destroy` n'a pas un tel champ : une
chaîne que n'importe qui peut écrire n'est pas l'accord d'une personne. Le
`requestState` est un HMAC sur la requête pour laquelle il a été émis et expire
après 300 secondes, si bien qu'une réponse donnée pour un objet ne peut pas être
réutilisée pour un autre. Si le client n'a pas dit qu'il peut poser une question à
l'utilisateur, l'appel est refusé plutôt qu'exécuté.

Sur la sémantique plus ancienne, le serveur émet lui-même la question comme une
requête sur le même flux et termine l'appel quand la réponse arrive.

## Révisions, historique et annulation

Une scène s'ouvre à la révision 1. Chaque écriture acceptée produit exactement une
révision : une transaction à cinq opérations est une révision, et un refus n'en
consomme aucune — ce qu'on annonce à l'appelant avoir changé est exactement ce
qu'un rejeu reproduit.

Chaque écriture nomme `expect_revision`. Une écriture qui nomme une autre
révision est refusée avec la révision où la scène se trouve et ne change rien, si
bien que deux écrivains ne peuvent pas s'écraser l'un l'autre en silence.
`scene.diff` lit les documents que l'historique garde par révision, et
l'historique en garde un par révision.

Un patch ne peut toucher que ce qui est peinturable. `id`, `kind` et
`children` sont de la structure, et une clé de config que l'objet n'a pas déjà est
refusée, si bien que la configuration d'un greffon ne peut pas être inventée de
l'extérieur. Une écriture ne peut pas non plus laisser la scène avec un problème
qu'elle n'a pas : les problèmes du document après l'écriture sont comparés à ceux
admis avant elle, et c'est pourquoi une scène à deux objets cassés se répare une
écriture à la fois.

`scene.history` déplace la position de lecture d'une révision à la fois. Annuler
restaure le document que cette révision portait, plutôt que d'inverser un diff ;
rétablir remonte vers l'avant. Une écriture après une annulation ouvre une nouvelle
ligne d'historique au lieu de ressusciter la branche annulée.

L'empreinte de chaque révision est le SHA-256 du TOML du document (`sha256`,
l'`digest_algorithm` que rapporte `scene.describe`). Deux moteurs qui s'accordent
sur le document s'accordent sur l'empreinte, quoi qu'ils aient dessiné.

## Rattacher un transport

Les verbes ne disent rien de la façon dont on les atteint. `wire::Server` lit une
ligne, modifie un `SceneState` et renvoie les lignes à écrire — `Outcome::Lines` ou
`Outcome::Quiet`. Un hôte fournit le flux d'octets et le cadrage (un message
JSON-RPC par ligne), et appelle `handle` pour chaque ligne.

Le binaire le fait exactement ainsi pour l'entrée et la sortie standard derrière
`midori run --serve-mcp` : un thread lit une ligne, la remet à un `LiveScene`, et
écrit ce qui revient, avec un vidage par message. Fermer l'entrée est la façon dont
le client dit qu'il a fini, et la fenêtre se ferme alors. Un hôte qui préfère un
transport HTTP ou websocket implémente la même boucle ; rien dans les verbes ne
change.

## La face HTTP

Le même wire répond aussi sur un écouteur HTTP/1.1 minimal, pour les
connecteurs qui ouvrent une connexion par appel : `midori run --serve-mcp-http
127.0.0.1:3024`, avec `--serve-mcp` ou à sa place. Les deux faces partagent la
même scène, et chacune garde un serveur à elle. Un appel est un `POST /mcp`
dont le corps est exactement un objet JSON-RPC, et la réponse est un objet
JSON, `Content-Type: application/json` — jamais un flux d'événements, si bien
qu'un client qui lit `resp.json()` n'a besoin de rien d'autre. Un message qui
ne demande pas de réponse reçoit `204` sans corps ; `GET /health` répond
`200` à une sonde de démarrage ; toute autre méthode sur `/mcp` est `405` ;
tout autre chemin est `404` ; une requête impossible à analyser est `400` ;
un corps de plus de 8 Mio est `413`. Le corps n'est lu que par son
`Content-Length`.

L'écouteur n'accepte que des adresses loopback, et ce premier tranchant ne
prend aucun identifiant : il est pour les connecteurs de cette machine. Une
adresse qui n'est pas loopback est refusée avant que la fenêtre s'ouvre.

Un processus est un serveur, tant que l'écouteur vit, et c'est ce qui fait que
deux ères se comportent sur une face de POST sans lien entre eux. Un connecteur
qui ouvre avec `initialize` met *toute la face* sur la sémantique plus ancienne,
celle de la poignée de main, et chaque POST suivant est servi ainsi — l'ère
reste collée, et aucun POST sur cette face ne porte le `_meta` qui dirait autre
chose. Pour l'unique consommateur loopback pour qui cette face existe, c'est la
bonne forme. Le prix est `object.destroy`. La sémantique ancienne interrompt par une
question le verbe qui exige l'accord d'une personne, et sur cette face la
question *est* la réponse : le POST qui a appelé le verbe reçoit pour réponse
une requête `elicitation/create` — un objet qui porte un `method` et pas de
`result`. Un connecteur sans état — un POST, une réponse lue — ne peut mener
la confirmation à son terme, et un client qui lit `result` prendra la question
pour un succès ; un connecteur qui n'a jamais dit qu'il pouvait demander est
refusé net. Un client qui fait l'inverse — renvoyer la question comme réponse
JSON-RPC du POST suivant — mène bien le verbe à son terme : le wire conclude
une réponse arrivée dans un POST ultérieur comme il conclut une réponse arrivée
sur la même connexion.

Voir aussi : [la ligne de commande](cli.md) · [architecture](architecture.md)
