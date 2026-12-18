<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>シーンエンジン：シーンは設定ファイル、プラグインが解釈し、Bevy が描画する</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · **日本語** · [한국어](../ko/README.md) · [Français](../fr/README.md) · [Español](../es/README.md) · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

シーンは 1 つの TOML 文書です。シーンはノードを列挙し、各ノードは自分がどんな
種類のものなのかを示します。その種類を所有するプラグインが、ノードに書かれた設定を
読み、[Bevy](https://bevyengine.org/) で描画します。エンジンはエンベロープを読み、
プラグインを見つけ、ノードを引き渡します——モデルやランプやテキストラベルが何なのかを、
エンジンが知ることはありません。

そのため、機能を追加するとはエンジンを編集することではありません。プラグインを
追加することです。どのノード種別を解釈するかを宣言するマニフェストと、それらのノードを
読む型を追加することです。公式の機能もプラグインです。エンジンに特別扱いはありません。

## シーン全体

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
  text = "ここに Rust でレイアウトしたものはない。"
  size = 48
  color = "#e6edf3"
```

ノードのエンベロープキーは、ちょうど `id`、`kind`、`transform`、`config`
（および `children`）だけです。それ以外は拒否されるので、誤記がプラグイン設定と
取り違えられることはなく、プラグイン設定がエンベロープを覆い隠すこともありません。

## 収録内容

| レイヤー | クレート |
| --- | --- |
| 契約 | `midori-scene`（文書のエンベロープ）、`midori-plugin`（マニフェスト、レジストリ、ディスパッチャー） |
| ランタイム | `midori-engine`（Bevy の配線）、`midori-cli`（`midori` バイナリ）、`midori-audio`（オーディオクロック）、`midori-mcp`（オブジェクト単位のプロトコル） |
| 公式プラグイン | `midori-ui`、`midori-shape`、`midori-model`、`midori-light`、`midori-anim`、`midori-sound`、`midori-physics`、`midori-particles` |

8 つのプラグインが 22 種類のノード種別を解釈します。`ui.node`、`ui.text`、
`shape.rect`、`model.gltf`、8 種類の `light.*`、`anim.track`、`anim.vector`、`anim.rotation`、`anim.morph`、`anim.fsm`、
`sound.wav`、`sound.bus`、`physics.world`、`physics.body`、`particles.field`。

## クイックスタート

```bash
cargo run -- validate scenes/hello.toml               # 解析して検査、ウィンドウなし
cargo run -- plugins                                  # 種別とその所有者
cargo run -- run scenes/hello.toml                    # ウィンドウを開いて動かす
cargo run -- render scenes/hello.toml --out hello.png # 静止画、ディスプレイサーバー不要
```

`render` はウィンドウではなくテクスチャに描画するので、ディスプレイサーバーも
Vulkan サーフェスも必要ありません。`scenes/` 以下にあるシーンがサンプルです。
`*.still.toml` が隣にあるものが、テストレーンがピクセル単位で検証するシーンです。

## 現状

エンジン、プラグイン契約、公式プラグインは動作します。サンプルのシーンは描画され、
MCP クライアントは実行中のシーンをオブジェクト単位で編集でき、オーディオクロックは
実際のサンプルからフレームの間隔を決め、アニメーショントラックは実時間ではなくシーン秒で
駆動され、物理レーンは実行をまたいでビット単位で再現可能です。

まだ無いものも、そのまま書きます。実行時のサードパーティプラグインの読み込みは
ありません（公式の一式はコンパイル済みです）；`midori-mcp` はトランスポート非依存です
——バイナリがそれを標準入力と標準出力で提供し、それ以外のトランスポートは
ホストの仕事です；GPU コンピュートの階層化は、出荷されておらず停止しています。
全リストは[ドキュメント](./README.md)にあります。

## ドキュメント

- [シーン文書](./scene-document.md) — TOML スキーマと、エンベロープが保証するもの
- [プラグイン](./plugins.md) — マニフェスト、契約、ディスパッチャーの規則
- [CLI](./cli.md) — すべてのサブコマンドとすべての終了コード
- [MCP](./mcp.md) — クライアントがシーンを編集する、オブジェクト単位のプロトコル
- [アーキテクチャ](./architecture.md) — 各クレートが知ることを許されている範囲
- [検証](./verification.md) — 静止画とピクセル比較が存在する理由

midori の名前は、*Blue Archive* のミレニアムゲーム開発部にいる **Midori Saiba**（才羽ミドリ）に
由来します。姉妹プロジェクトである aris がすでに代表している部活です。aris が世界を
存在させるものだとしたら、midori はそれを描くものであり、自分で描きたい人の手に
ペンを渡します。

## ライセンス

SySL 1.0 — 詳細は [LICENSE](../../LICENSE) を参照してください。
