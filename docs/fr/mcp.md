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
répond avec les dix outils avec `ttlMs` et `cacheScope` en tête du résultat, et non
dans `_meta`.

Un résultat est `structuredContent` — le JSON propre au verbe — plus le même JSON
en un bloc de texte, pour les clients qui ne lisent que du texte. Un verbe qui
refuse est un *résultat* avec `isError: true`, parce qu'un refus est au modèle de
le corriger, non au transport d'y renoncer.

## Les dix verbes

| Verbe | Intention | Refuse |
| --- | --- | --- |
| `scene.describe` | L'id, la révision, l'empreinte, le mode de caméra, le nombre d'objets. | Rien ; lecture seule. |
| `object.get` | Un objet par id : genre, transformation, config. | Un id qu'aucun objet n'a. |
| `object.query` | Des objets par genre et un champ de config ; 50 par défaut. | Rien ; lecture seule. |
| `scene.diff` | Ce qui a changé entre deux révisions. | Une révision absente de l'historique. |
| `object.spawn` | Un nouvel objet : genre, config, position. | Une révision périmée, un id déjà pris, une écriture rejetée. |
| `object.update` | Des clés de config existantes, ou des axes. | Une révision périmée, une clé qui lui manque, une opération sans effet. |
| `scene.validate` | Le document vérifié, greffons compris. | Rien ; rapport seulement. |
| `object.destroy` | Un objet, avec son sous-arbre. | Une révision périmée, un id manquant, pas de confirmation. |
| `scene.transaction` | Plusieurs opérations, toutes ou aucune. | Une révision périmée, plus de 20 opérations, une opération sans effet. |
| `scene.history` | `list`, `undo` ou `redo`. | Un pas au-delà d'une des deux extrémités de l'historique. |

`binding.attach` n'en fait pas partie. Il lui faut une source de données à
laquelle se rattacher, et le moteur n'en a pas encore, si bien que le dixième
verbe est `scene.validate` plutôt qu'un verbe qui ne fait rien.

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

Voir aussi : [la ligne de commande](cli.md) · [architecture](architecture.md)
