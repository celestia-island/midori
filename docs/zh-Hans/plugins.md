# 插件

一个插件是固定场景配置中某一部分的解释器。它带有一份清单，命名自己拥有的节点类型，
引擎把那些类型的每一个节点都交给它，连同原始配置。增加一项能力就是增加一个插件；
引擎不变。

## 清单

文件是 `akivili.plugin.toml`，一份 schema 1 的 akivili 插件清单，规则是 akivili 的：
`schema` 必须是 `1`，`id` 匹配 `^[a-z0-9][a-z0-9-]*$` 且在一个注册表里唯一，
`version` 是 SemVer，`provider` 不得为空，`title_i18n` 与 `description_i18n` 的
语言键也不得为空。这个 crate 不为之定义类型的键——akivili 自己的 `[[resources]]`、
`[[agents]]`、`capabilities`——原样保留而不是被拒绝，好让这份清单在 akivili
宿主里仍然可以装载。

midori 增加的是一个小节：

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

一条类型声明带三个字段。`kind` 是场景节点写下的名字，至少要有两个用点分隔的 slug 段；
`summary` 是给列表用的一句话，不得为空；`space` 是 `world` 或 `interface`，默认
`world`。这一节至少要命名一个类型，一个类型不得在同一份清单里出现两次，两个插件不得
认领同一个类型。

`form` 是一个只有一项的封闭词汇表：`"scene.native"`，一个编译进可执行文件的插件。
`"wasm.component"` 是 akivili 的动态形式，会被拒绝并给出说明——它是计划中的路径，
不是受支持的路径。

## 契约

`ScenePlugin` 有两个必需方法和五个带默认方法体的方法。

| 方法 | 它做什么 |
| --- | --- |
| `manifest` | 命名本插件所拥有类型的那份清单。 |
| `mount` | 渲染一个所拥有类型的节点；用 `MountError` 拒绝它。 |
| `refresh` | 把改动过的 `config` 应用到它所在的节点上，或者请求重新挂载一次。 |
| `build` | 添加插件的运行期系统，只一次，在场景挂载之前。 |
| `files` | 节点的 `(config key, path)` 对，供内容管线使用。 |
| `owns` | 插件是否拥有某个类型，依据是它的清单。 |
| `title` | 插件在某个语言下的标题，回退到它的描述，再回退到它的 id。 |

对插件所拥有类型的每个节点，`mount` 各运行一次。插件读节点的 `config`——写错的
时候用 `MountError` 拒绝该节点——通过 `MountCtx::insert` 添加组件，并可以用
`MountCtx::with_children` 在节点之下生成自己的实体。从不调用 `mount_children` 的
插件，会替它把该节点的场景子节点挂载成节点实体的子节点；调用了的插件就接过这件事，
它挂载的就是全部被挂载的东西。

一个在编辑过程中显示着的场景里，若有节点的 `config` 改了，`refresh` 就运行。
节点保留它的实体、它的变换和它的子节点；插件替换自己放在那里的东西并返回
`Refreshed::Applied`，或者给出 `NeedsMount`，节点就再被挂载一次。默认是
`NeedsMount`：永远正确，只是不够稳定。

`files` 按原样返回路径，相对于场景自己的目录。插件生成的一切都必须挂在节点实体之下：
一个在编辑过程中显示着的场景在每次改动之后都被整个卸下再挂载一次，卸出去的是
节点实体以及它下面的一切，所以一个散逸到世界里的实体会比它的节点活得久。不是实体的
状态——一个声部、一个句柄、资源里的一项——在节点消失时由插件负责释放，
通过 `RemovedComponents<SceneNodeRef>`。

## 两个空间

一个类型声明 `space`，而单凭这个空间就决定了分发器如何把一个节点接到它的父节点上。

| 节点 | 父节点 | 挂接方式 |
| --- | --- | --- |
| 世界 | 世界，或场景根 | `ChildOf`——它继承变换 |
| 界面 | 界面 | `ChildOf`——一棵 UI 树里的另一棵 UI 树 |
| 界面 | 世界，或场景根 | 什么都不用：作为 UI 根挂载 |
| 世界 | 界面 | 拒绝 |

第三行是 Bevy 对一棵 UI 树的要求：它的根是一个没有父节点的 `Node`，而挂在别的东西
下面的 `Node` 永远不会被布局。分发器把这样的节点提到顶层，并用 `SceneParent` 记下
它写在哪儿。第四行被拒绝，是因为界面节点没有变换可用来给子节点定位；写在界面节点上的
`transform` 出于同样的理由被拒绝。

一个被拒绝的节点不会中止场景：错误被记录下来，该节点以及写在它下面的一切都被排除，
挂载带着兄弟节点继续——于是一次就能让作者看到所有问题，而每条消息都说明它带走了
文档的多少。

## Transform 属于分发器

分发器把 `[nodes.transform]` 写进节点实体，文档什么都没写时写入单位变换。插件不得覆盖它：
在节点上写 `Transform::from_scale(..)` 会清掉它的平移，于是每个模型都站在原点，
画面看起来像「只画了其中一个」。缩放属于承载资产的那个子实体；平移属于节点。

## 插件可以依赖什么

一个官方插件依赖 `midori-plugin` 和 Bevy，外加契约自己的配置类型所建立在其上的那些
crate——`serde`、`thiserror`，以及物理插件用的 `rapier3d`，因为它的职责就是跑一个
物理引擎。它不得依赖引擎、CLI、场景 crate 或者另一个插件。根 crate 的测试用 TOML
解析器读每一份 `packages/*/Cargo.toml` 并强制这份清单：边界是事实，而不是约定。

## 官方插件集

八个插件拥有二十二种类型。

| 插件 | 类型 | 它解释什么 |
| --- | --- | --- |
| `midori-ui` | `ui.node`、`ui.text` | 界面空间里的 Flexbox 容器与文本段。 |
| `midori-shape` | `shape.rect` | 一个填充的轴对齐矩形，作为 Bevy sprite。 |
| `midori-model` | `model.gltf` | 世界空间里的一件 glTF 资产，着色，或按原样绘制 —— 并可播放文件自带的动画剪辑，按场景时钟走。 |
| `midori-light` | 八种 `light.*` 类型 | 由场景自己放置的灯。 |
| `midori-anim` | `anim.track`、`anim.vector`、`anim.rotation`、`anim.morph`、`anim.fsm` | 单个轴、三轴同时、或整个朝向（slerp）的关键帧 —— 线性、平滑（three.js 的三次样条）或离散；一条具名状态的时间线。 |
| `midori-sound` | `sound.bus`、`sound.wav` | 一组具名的声音；一段取自某个时刻的 WAV。 |
| `midori-physics` | `physics.world`、`physics.body` | 重力与步长；一个带质量的形状。 |
| `midori-particles` | `particles.field` | 一个在帧来晚时变稀的粒子场。 |

这八种是 `light.ambient`、`light.directional`、`light.environment`、
`light.headlight`、`light.hemisphere`、`light.point`、`light.rect` 和
`light.spot`。只有 `ui.node` 与 `ui.text` 声明 `space = "interface"`；其他每个类型
都在世界空间。`midori plugins` 从清单里打印这张表，`midori validate` 为每个节点
点名拥有它的插件。

另见：[场景文档](scene-document.md) · [每个 crate 可以知道什么](architecture.md)
