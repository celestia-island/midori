<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>一个场景引擎：场景即配置文件，插件解释它们，Bevy 负责渲染</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

**简体中文** · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · [한국어](../ko/README.md) · [Français](../fr/README.md) · [Español](../es/README.md) · [Русский](../ru/README.md) · [العربية](../ar/README.md)

</div>

一个场景就是一份 TOML 文档。它列出节点；每个节点说明自己是哪一类事物；
拥有该类型的插件读出写在节点上的配置，并用 [Bevy](https://bevyengine.org/) 把它画出来。
引擎读取信封，找到插件，把节点交给它——引擎从不知道模型、灯
或者文本标签是什么。

所以增加一项能力并不意味着改动引擎。它意味着增加一个插件：
一份声明自己解释哪些节点类型的清单，以及一个读取这些节点的类型。
官方功能也是插件；引擎没有特例。

## 一个完整的场景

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

一个节点的信封键恰好是 `id`、`kind`、`transform` 和 `config`（外加 `children`）。
其他任何东西都会被拒绝，因此一个拼写错误绝不会被误认为插件配置——
插件配置也绝不会遮蔽信封。

## 发布内容

| 层 | Crate |
| --- | --- |
| 契约 | `midori-scene`（文档信封）、`midori-plugin`（清单、注册表、分发器） |
| 运行时 | `midori-engine`（Bevy 接线）、`midori-cli`（`midori` 可执行文件）、`midori-audio`（音频时钟）、`midori-mcp`（对象级协议） |
| 官方插件 | `midori-ui`、`midori-shape`、`midori-model`、`midori-light`、`midori-anim`、`midori-sound`、`midori-physics`、`midori-particles` |

八个插件解释二十二种节点类型：`ui.node`、`ui.text`、`shape.rect`、
`model.gltf`、八种 `light.*` 类型、`anim.track`、`anim.vector`、`anim.rotation`、`anim.morph`、`anim.fsm`、`sound.wav`、
`sound.bus`、`physics.world`、`physics.body` 和 `particles.field`。

## 快速开始

```bash
cargo run -- validate scenes/hello.toml               # 解析并检查，不开窗口
cargo run -- plugins                                  # 类型及各自的归属
cargo run -- run scenes/hello.toml                    # 开窗口并驱动它
cargo run -- render scenes/hello.toml --out hello.png # 静帧，无需显示服务器
```

`render` 画进一张纹理而不是一个窗口，因此它不需要显示服务器，也不需要
Vulkan 表面。`scenes/` 下的场景就是示例；紧挨着一个 `*.still.toml` 的那些，
就是测试通道逐像素断言的场景。

## 状态

引擎、插件契约和官方插件都能工作：示例场景可以渲染，MCP 客户端可以逐个对象
编辑运行中的场景，音频时钟用真实采样为帧定速，动画轨道由场景秒而不是墙钟
时间驱动，物理通道在多次运行之间逐位可复现。

还没做到的，直说：运行时没有第三方插件加载（官方插件集是编译进去的）；
`midori-mcp` 与传输无关——可执行文件用标准输入和输出提供它，其他任何传输都是宿主的事；
GPU 计算分层已经停下，并未交付。完整清单见[文档](./README.md)。

## 文档

- [场景文档](./scene-document.md) —— TOML 结构定义与信封所保证的内容
- [插件](./plugins.md) —— 清单、契约和分发器规则
- [CLI](./cli.md) —— 每个子命令和每个退出码
- [MCP](./mcp.md) —— 客户端借以编辑场景的对象级协议
- [架构](./architecture.md) —— 每个 crate 被允许知道什么
- [验证](./verification.md) —— 静帧和像素比较为什么存在

midori 的名字取自 *《蔚蓝档案》* 中千年游戏开发部的 **Midori Saiba**（才羽ミドリ）——
也就是兄弟项目 aris 已经代表的那个社团。如果 aris 是让一个世界存在的那一方，
midori 就是把它画出来的那一方，并把笔交给任何想画自己世界的人。

## 许可证

SySL 1.0 —— 见 [LICENSE](../../LICENSE)。
