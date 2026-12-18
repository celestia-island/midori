# 플러그인

플러그인은 고정된 장면 설정의 일부를 해석하는 해석기다. 자기가 소유한 노드 종류를
명시하는 매니페스트를 함께 내보내고, 엔진은 그 종류에 속한 모든 노드를 원본 설정째로
플러그인에 넘긴다. 기능을 더하는 일은 플러그인을 더하는 일이다. 엔진은 바뀌지 않는다.

## 매니페스트

파일 이름은 `akivili.plugin.toml`이고, 스키마 1의 akivili 플러그인 매니페스트이며,
규칙도 akivili의 것이다: `schema`는 `1`이어야 하고, `id`는 `^[a-z0-9][a-z0-9-]*$`와
일치하며 레지스트리에서 유일하고, `version`은 SemVer이며, `provider`는 비어 있을 수
없고, `title_i18n`과 `description_i18n`의 로케일 키도 비어 있을 수 없다. 이 크레이트가
타입으로 정의하지 않는 키 — akivili 자신의 `[[resources]]`, `[[agents]]`,
`capabilities` — 는 거부되지 않고 그대로 보존되므로, 매니페스트는 akivili 호스트에서도
적재 가능한 상태로 남는다.

midori가 더하는 것은 한 섹션이다:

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

종류 선언은 세 필드를 담는다. `kind`는 장면 노드가 적는 이름이며 점으로 구분된 슬러그
조각을 최소 둘 필요로 한다; `summary`는 목록을 위해 쓰는 한 문장이며 비어 있을 수 없다;
`space`는 `world` 또는 `interface`이고 기본값은 `world`다. 이 섹션은 종류를 최소 하나
이름으로 지목해야 하고, 한 매니페스트 안에서 같은 종류가 두 번 나올 수 없으며, 두
플러그인이 한 종류를 차지할 수도 없다.

`form`은 항목이 하나뿐인 닫힌 어휘다: `"scene.native"`, 즉 바이너리에 컴파일되어 들어가는
플러그인이다. `"wasm.component"`는 akivili의 동적 형태이며 설명과 함께 거부된다. 그것은
계획된 경로이고, 지원되는 경로가 아니다.

## 계약

`ScenePlugin`에는 필수 메서드가 둘, 기본 본문을 가진 메서드가 다섯 있다.

| 메서드 | 하는 일 |
| --- | --- |
| `manifest` | 플러그인이 소유한 종류를 명시하는 매니페스트. |
| `mount` | 소유한 종류의 노드 하나를 렌더링한다; `MountError`로 그것을 거부한다. |
| `refresh` | 바뀐 `config`를 자기가 서 있는 노드에 적용하거나, 다시 마운트해 달라고 요청한다. |
| `build` | 장면이 마운트되기 전에 플러그인의 실행 시점 시스템을 한 번 더한다. |
| `files` | 콘텐츠 파이프라인을 위한 노드의 `(config key, path)` 쌍. |
| `owns` | 매니페스트를 근거로, 플러그인이 어떤 종류를 소유하는지 여부. |
| `title` | 로케일별 플러그인 제목으로, 설명, 그다음 id 순으로 물러난다. |

`mount`는 플러그인이 소유한 종류의 노드마다 한 번 실행된다. 플러그인은 노드의 `config`를
읽고 — 그것이 틀렸을 때는 `MountError`로 노드를 거부하고 — `MountCtx::insert`로 컴포넌트를
더하며, `MountCtx::with_children`으로 노드 아래에 자기 엔티티를 스폰할 수 있다.
`mount_children`을 한 번도 호출하지 않는 플러그인은 노드의 장면 자식들을 노드 엔티티의
자식으로 대신 마운트받는다; 호출하는 플러그인은 그 일을 넘겨받고, 자기가 마운트한 것이
마운트되는 전부가 된다.

`refresh`는 편집 중에 표시되고 있는 장면에서 `config`가 바뀐 노드가 있을 때 실행된다.
노드는 자기 엔티티와 트랜스폼과 자식을 그대로 유지한다; 플러그인은 자기가 거기 넣은 것을
바꾸고 `Refreshed::Applied`를 반환하거나, `NeedsMount`를 말하면 노드가 다시 마운트된다.
기본값은 `NeedsMount`다: 늘 옳고, 다만 덜 안정적일 뿐이다.

`files`는 경로를 적힌 그대로, 장면 자체의 디렉터리를 기준으로 반환한다. 플러그인이
스폰하는 모든 것은 노드 엔티티 아래에 매달려야 한다: 편집 중에 표시되는 장면은 바뀔
때마다 걷어내고 다시 마운트되며, 나가는 것은 노드 엔티티와 그 아래 전부이므로, 세계에
느슨하게 스폰된 엔티티는 자기 노드보다 오래 살아남는다. 엔티티가 아닌 상태 — 보이스,
핸들, 리소스의 항목 — 는 노드가 사라질 때 `RemovedComponents<SceneNodeRef>`를 통해
플러그인이 놓아야 한다.

## 두 공간

종류는 `space`를 선언하고, 디스패처가 노드를 부모에 어떻게 붙이는지는 그 공간만으로
정해진다.

| 노드 | 부모 | 붙는 방식 |
| --- | --- | --- |
| 월드 | 월드, 또는 장면 루트 | `ChildOf` — 트랜스폼을 상속한다 |
| 인터페이스 | 인터페이스 | `ChildOf` — UI 트리 안의 UI 트리 |
| 인터페이스 | 월드, 또는 장면 루트 | 아무것도 아님: UI 루트로 마운트된다 |
| 월드 | 인터페이스 | 거부된다 |

세 번째 행은 Bevy가 UI 트리에 요구하는 것이다: 그 루트는 부모가 없는 `Node`이고, 그 밖의
것 아래에 있는 `Node`는 결코 레이아웃되지 않는다. 디스패처는 그런 노드를 맨 위로 올리고
문서에서 어디에 적혔는지를 `SceneParent`에 기록한다. 네 번째 행이 거부되는 이유는
인터페이스 노드에는 자식을 배치할 트랜스폼이 없기 때문이다; 그런 노드에 적힌
`transform`도 같은 이유로 거부된다.

거부된 노드가 장면을 중단시키지는 않는다: 오류가 기록되고, 그 노드와 그 아래 적힌 모든
것이 빠지며, 마운트는 형제들로 계속된다. 그래서 저자는 한 번에 모든 문제를 보고, 각
메시지는 그 문제가 문서의 어디까지를 데려가는지 말한다.

## 트랜스폼은 디스패처의 것이다

디스패처는 `[nodes.transform]`을 노드 엔티티에 적고, 문서가 아무것도 적지 않았을 때는
항등을 적는다. 플러그인은 그것을 덮어써서는 안 된다: 노드에 `Transform::from_scale(..)`을
적으면 그 이동이 지워지고, 모든 모델이 원점에 서며, 그림은 "둘 중 하나만 그려졌다"처럼
보인다. 스케일은 자산을 지닌 자식 엔티티의 것이고, 이동은 노드의 것이다.

## 플러그인이 의존할 수 있는 것

공식 플러그인은 `midori-plugin`과 Bevy, 그리고 계약 자체의 config 타입이 기대는
크레이트들에 의존한다 — `serde`, `thiserror`, 그리고 물리 엔진을 돌리는 것이 일인 물리
플러그인의 경우 `rapier3d`. 엔진, CLI, 장면 크레이트, 다른 플러그인에는 의존할 수 없다.
루트 크레이트의 테스트가 모든 `packages/*/Cargo.toml`을 TOML 파서로 읽어 그 목록을
강제한다: 경계는 관례가 아니라 사실이다.

## 공식 집합

여덟 개 플러그인이 스물두 가지 종류를 소유한다.

| 플러그인 | 종류 | 해석하는 것 |
| --- | --- | --- |
| `midori-ui` | `ui.node`, `ui.text` | 인터페이스 공간의 플렉스박스 컨테이너와 텍스트 런. |
| `midori-shape` | `shape.rect` | 축에 정렬된 채워진 사각형, Bevy 스프라이트로서. |
| `midori-model` | `model.gltf` | 월드 공간의 glTF 자산, 색을 입히거나 저자가 만든 그대로 — 파일 자체의 애니메이션 클립도 장면 시계에 맞춰 재생한다. |
| `midori-light` | 여덟 가지 `light.*` 종류 | 장면이 스스로 놓는 조명. |
| `midori-anim` | `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm` | 한 축 또는 세 축 동시의 키프레임 — 선형, 스무스(three.js의 3차 스플라인), 이산; 이름 붙은 상태들의 타임라인. |
| `midori-sound` | `sound.bus`, `sound.wav` | 이름 붙은 소리 묶음; 특정 시점의 WAV. |
| `midori-physics` | `physics.world`, `physics.body` | 중력과 스텝 길이; 질량을 가진 형상. |
| `midori-particles` | `particles.field` | 프레임이 늦으면 성겨지는 파티클 필드. |

그 여덟은 `light.ambient`, `light.directional`, `light.environment`, `light.headlight`,
`light.hemisphere`, `light.point`, `light.rect`, `light.spot`이다. `space = "interface"`를
선언하는 것은 `ui.node`와 `ui.text`뿐이며, 다른 모든 종류는 월드 공간에 있다.
`midori plugins`는 이 표를 매니페스트에서 출력하고, `midori validate`는 노드마다 소유
플러그인의 이름을 말한다.

함께 보기: [장면 문서](scene-document.md) · [각 크레이트가 알 수 있는 것](architecture.md)
