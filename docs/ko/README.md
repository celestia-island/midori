<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>장면 엔진: 장면은 설정 파일이고, 플러그인이 해석하며, Bevy가 그린다</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · **한국어** · [Français](../fr/README.md) · [Español](../es/README.md) · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

장면은 TOML 문서 하나다. 장면은 노드를 이름으로 나열하고, 각 노드는 자신이 어떤
종류인지 밝힌다. 그 종류를 소유한 플러그인이 노드에 적힌 설정을 읽어
[Bevy](https://bevyengine.org/)로 그린다. 엔진은 엔벨로프를 읽고, 플러그인을 찾아,
노드를 넘긴다. 엔진은 모델이 무엇인지, 램프가 무엇인지, 텍스트 라벨이 무엇인지는
알지 못한다.

그래서 기능을 추가한다는 것은 엔진을 고치는 일이 아니다. 플러그인을 추가하는 일이다.
어떤 노드 종류를 해석하는지 선언하는 매니페스트와, 그 노드를 읽는 타입 하나다. 공식
기능도 플러그인이다. 엔진에는 특별 취급이 없다.

## 장면 전체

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
  text = "여기서 러스트로 배치한 것은 없다."
  size = 48
  color = "#e6edf3"
```

노드의 엔벨로프 키는 `id`, `kind`, `transform`, `config`, 그리고 `children`뿐이다.
그 밖의 것은 거부되므로, 오타가 플러그인 설정으로 오해될 일도, 플러그인 설정이
엔벨로프를 가릴 일도 없다.

## 제공되는 것

| 계층 | 크레이트 |
| --- | --- |
| 계약 | `midori-scene`(문서 엔벨로프), `midori-plugin`(매니페스트, 레지스트리, 디스패처) |
| 런타임 | `midori-engine`(Bevy 배선), `midori-cli`(`midori` 바이너리), `midori-audio`(오디오 클럭), `midori-mcp`(객체 수준 프로토콜) |
| 공식 플러그인 | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

여덟 개 플러그인이 스물두 가지 노드 종류를 해석한다: `ui.node`, `ui.text`, `shape.rect`,
`model.gltf`, 여덟 가지 `light.*` 종류, `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm`, `sound.wav`, `sound.bus`,
`physics.world`, `physics.body`, `particles.field`.

## 빠른 시작

```bash
cargo run -- validate scenes/hello.toml               # 구문 분석과 검사만, 창은 열지 않음
cargo run -- plugins                                  # 어떤 종류가 있고 누가 소유하는지
cargo run -- run scenes/hello.toml                    # 창을 열고 장면을 구동한다
cargo run -- render scenes/hello.toml --out hello.png # 스틸 한 장, 디스플레이 서버 불필요
```

`render`는 창 대신 텍스처에 그리므로, 디스플레이 서버도 Vulkan 서피스도 필요 없다.
`scenes/` 아래의 장면들이 예제이며, `*.still.toml`이 옆에 있는 장면이 테스트 레인이
픽셀 단위로 검증하는 장면이다.

## 상태

엔진과 플러그인 계약, 공식 플러그인은 동작한다. 예제 장면이 렌더링되고, MCP 클라이언트가
실행 중인 장면을 객체 단위로 편집할 수 있으며, 오디오 클럭이 실제 샘플을 기준으로 프레임
진행을 맞추고, 애니메이션 트랙은 벽시계 시간이 아니라 장면 시간(초)으로 구동되며, 물리
레인은 실행할 때마다 비트 단위로 재현된다.

아직 없는 것도 분명히 적는다. 런타임에 서드파티 플러그인을 적재하는 기능은 없다(공식
플러그인 집합은 컴파일되어 들어 있다). `midori-mcp`는 전송 방식에 독립적이다. 바이너리가
표준 입출력으로 그 프로토콜을 제공하며, 그 밖의 전송은 호스트의 몫이다. GPU 컴퓨트 계층화는
출시되지 않고 멈춰 있다. 전체 목록은 [문서](./README.md)에 있다.

## 문서

- [장면 문서](./scene-document.md) — TOML 스키마와 엔벨로프가 보장하는 것
- [플러그인](./plugins.md) — 매니페스트, 계약, 그리고 디스패처 규칙
- [CLI](./cli.md) — 모든 서브커맨드와 모든 종료 코드
- [MCP](./mcp.md) — 클라이언트가 장면을 편집하는 객체 수준 프로토콜
- [아키텍처](./architecture.md) — 각 크레이트가 알 수 있는 것
- [검증](./verification.md) — 스틸과 픽셀 비교가 왜 있는지

midori는 *블루 아카이브*의 밀레니엄 게임 개발부 소속 **사이바 미도리**(才羽ミドリ)에서
이름을 따왔다. 그 부는 자매 프로젝트 aris가 이미 대표한다. aris가 세계를 존재하게
만드는 것이라면, midori는 그 세계를 그리는 것이며, 자기 세계를 그리고 싶은 누구에게나
펜을 건넨다.

## 라이선스

SySL 1.0 — [LICENSE](../../LICENSE)를 참조한다.
