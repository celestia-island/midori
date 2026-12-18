<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>場景引擎：場景是設定檔，外掛解讀它們，Bevy 渲染它們</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · **繁體中文** · [日本語](../ja/README.md) · [한국어](../ko/README.md) · [Français](../fr/README.md) · [Español](../es/README.md) · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

一個場景就是一份 TOML 文件。它指名節點；每個節點說明自己是哪一類東西；擁有那一類
的外掛讀取寫在節點上的設定，並用 [Bevy](https://bevyengine.org/) 把它畫出來。
引擎讀取封套、找到外掛，然後把節點交出去——它從不知道什麼是模型、燈光
或文字標籤。

所以新增一項能力並不意味著修改引擎。它意味著新增一個外掛：一份資訊清單，宣告它
解讀哪些節點類別，再加上一個讀取這些節點的型別。官方功能也是外掛；引擎沒有
任何特例。

## 一個完整的場景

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
  text = "Nothing here was laid out in Rust."
  size = 48
  color = "#e6edf3"
```

一個節點的封套鍵恰好是 `id`、`kind`、`transform` 與 `config`
（外加 `children`）。其他任何東西一律被拒絕，所以錯字永遠不會被誤認為外掛設定——
而外掛設定也永遠不會遮蔽封套。

## 隨附內容

| 層 | crate |
| --- | --- |
| 契約 | `midori-scene`（文件封套）、`midori-plugin`（資訊清單、登錄表、分派器） |
| 執行時 | `midori-engine`（Bevy 接線）、`midori-cli`（`midori` 二進位檔）、`midori-audio`（音訊時鐘）、`midori-mcp`（物件層級協定） |
| 官方外掛 | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

八個外掛解讀二十二種類別：`ui.node`、`ui.text`、`shape.rect`、`model.gltf`、八種
`light.*` 類別、`anim.track`、`anim.vector`、`anim.rotation`、`anim.morph`、`anim.fsm`、`sound.wav`、`sound.bus`、`physics.world`、
`physics.body` 與 `particles.field`。

## 快速開始

```bash
cargo run -- validate scenes/hello.toml               # 剖析並檢查，不開視窗
cargo run -- plugins                                  # 有哪些類別，以及誰擁有它們
cargo run -- run scenes/hello.toml                    # 開啟視窗並驅動它
cargo run -- render scenes/hello.toml --out hello.png # 一張靜止圖，不需顯示伺服器
```

`render` 把畫面畫進紋理而不是視窗，所以它既不需要顯示伺服器，也不需要 Vulkan 表面。
`scenes/` 下的場景就是範例；緊鄰著 `*.still.toml` 的那些，正是測試車道逐像素
斷言的那些。

## 狀態

引擎、外掛契約與官方外掛都能運作：範例場景可以渲染，MCP 客戶端可以逐一物件地
編輯執行中的場景，音訊時鐘依真實樣本為影格定步調，動畫軌道由場景秒數驅動
而不是牆鐘時間，物理車道在多次執行之間逐位元可重現。

還沒做到的，也照直說：執行時沒有第三方外掛載入（官方那一組是編譯進去的）；
`midori-mcp` 與傳輸方式無關——二進位檔經標準輸入與輸出提供它，其他任何傳輸
都是宿主的事；GPU 運算分層則是停下來而不是出貨。完整清單見[文件](./README.md)。

## 文件

- [場景文件](./scene-document.md) —— TOML 綱要，以及封套保證了什麼
- [外掛](./plugins.md) —— 資訊清單、契約，以及分派器的規則
- [CLI](./cli.md) —— 每個子命令與每個結束代碼
- [MCP](./mcp.md) —— 客戶端據以編輯場景的物件層級協定
- [架構](./architecture.md) —— 每個 crate 被允許知道什麼
- [驗證](./verification.md) —— 靜止圖與像素比對為什麼存在

midori 得名自 *Blue Archive* 中千年遊戲開發部的**才羽ミドリ**（Midori Saiba）——姊妹專案
aris 已經代表的那個社團。如果 aris 讓一個世界得以存在，midori 就是把它畫出來，
並把筆交給任何想自己動手畫的人。

## 授權條款

SySL 1.0 —— 見 [LICENSE](../../LICENSE)。
