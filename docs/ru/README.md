<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>Движок сцен: сцены — это файлы конфигурации, плагины их интерпретируют, Bevy их рисует</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · [한국어](../ko/README.md) · [Français](../fr/README.md) · [Español](../es/README.md) · **Русский** · [العربية](../ar/README.md)

</div>

Сцена — это один документ TOML. Она называет узлы; каждый узел говорит,
какого он вида; плагин, которому принадлежит этот вид, читает конфигурацию,
записанную на узле, и рисует его с помощью [Bevy](https://bevyengine.org/).
Движок читает обёртку, находит плагин и передаёт ему узел — он никогда не
узнаёт, что такое модель, лампа или текстовая метка.

Поэтому добавить возможность — значит не править движок. Это значит добавить
плагин: манифест, который объявляет, какие виды узлов он интерпретирует, и тип,
который читает эти узлы. Официальные возможности — тоже плагины; движок не
получает особых случаев.

## Сцена целиком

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

Ключи обёртки узла — ровно `id`, `kind`, `transform` и `config` (плюс
`children`). Всё остальное отвергается, так что опечатку невозможно принять
за конфигурацию плагина — и конфигурация плагина не может перекрыть обёртку.

## Что поставляется

| Слой | Крейты |
| --- | --- |
| Контракт | `midori-scene` (обёртка документа), `midori-plugin` (манифест, реестр, диспетчер) |
| Среда исполнения | `midori-engine` (связывание с Bevy), `midori-cli` (бинарник `midori`), `midori-audio` (аудиочасы), `midori-mcp` (протокол уровня объектов) |
| Официальные плагины | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

Восемь плагинов интерпретируют двадцать два вида узлов: `ui.node`, `ui.text`,
`shape.rect`, `model.gltf`, восемь видов `light.*`, `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm`,
`sound.wav`, `sound.bus`, `physics.world`, `physics.body` и `particles.field`.

## Быстрый старт

```bash
cargo run -- validate scenes/hello.toml               # проверить и разобрать, без окна
cargo run -- plugins                                  # виды узлов и кто ими владеет
cargo run -- run scenes/hello.toml                    # открыть окно и управлять им
cargo run -- render scenes/hello.toml --out hello.png # статичный кадр, без сервера дисплея
```

`render` рисует в текстуру, а не в окно, поэтому ему не нужны ни сервер
дисплея, ни поверхность Vulkan. Сцены в `scenes/` — это примеры; те, рядом с
которыми лежит `*.still.toml`, — те, что тестовые полосы сверяют пиксель за
пикселем.

## Состояние

Движок, контракт плагинов и официальные плагины работают: примеры сцен
рисуются, клиент MCP может править работающую сцену объект за объектом,
аудиочасы задают темп кадрам по фактическим отсчётам, дорожки анимации
ведутся по секундам сцены, а не по времени машины, и физическая полоса
побитово воспроизводима от запуска к запуску.

Чего ещё нет — и это сказано прямо: загрузки сторонних плагинов во время
работы нет (официальный набор скомпилирован); `midori-mcp` не зависит от
транспорта — бинарник обслуживает его на стандартном вводе и выводе, а любой
другой транспорт — задача хоста; и расчёт на GPU, распределённый по уровням,
остановлен, а не выпущен. Полный список — в [документации](./README.md).

## Документация

- [Документы сцен](./scene-document.md) — схема TOML и то, что гарантирует обёртка
- [Плагины](./plugins.md) — манифест, контракт и правила диспетчера
- [CLI](./cli.md) — каждая подкоманда и каждый код выхода
- [MCP](./mcp.md) — протокол уровня объектов, через который клиент правит сцену
- [Архитектура](./architecture.md) — что позволено знать каждому крейту
- [Проверка](./verification.md) — зачем существуют статичные кадры и сравнения пикселей

midori назван в честь **Мидори Сайба** (才羽ミドリ) из отдела разработки игр
«Миллениум» в *Blue Archive* — клуба, который уже представляет родственный
проект aris. Если aris — это то, что заставляет мир существовать, то midori —
то, что его рисует, и передаёт перо тому, кто хочет нарисовать свой.

## Лицензия

SySL 1.0 — см. [LICENSE](../../LICENSE).
