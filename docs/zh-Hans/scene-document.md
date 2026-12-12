# 场景文档

一个场景就是一份 TOML 文档。信封归 `midori-scene` 所有：schema 编号、场景 id、
一个可选的窗口、一台相机、若干离屏相机，以及一棵节点树。一个节点*意味着*什么，
归拥有它那个类型的插件管。

## 文档

顶层键恰好六个；出现别的键，就是一条点名它们的解析错误。`schema` 与 `id` 是必需的，
其余默认缺省或为空。`id` 是一个 slug（`^[a-z0-9][a-z0-9-]*$`）。`window` 说明窗口
怎么创建，`camera` 说明场景怎么被看，`cameras` 命名若干离屏视图，`nodes` 装根节点。
空的 `nodes` 数组算一个问题，而不是一个合法场景——除非相机声明了天空盒，
那本身已经是一幅图。

`schema` 必须是 `1`。其他任何值都会被拒绝，报
`unsupported schema 2 (this engine speaks schema 1)`：这个数字是一道前向兼容的
警戒线，所以旧引擎会拒绝一份更新的文档，而不是忽略它不认识的键。

## 节点信封

```toml
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
```

只允许 `id`、`kind`、`transform`、`config` 和 `children`。出现第六个键，解析就以
`unknown field … expected one of …` 失败，所以一个笔误绝不会被当成插件配置，
插件配置也绝不会遮蔽信封键。`config` 原样到达插件。`id` 在整棵树里唯一；
`kind` 至少要有两个用点分隔的 slug 段，命名空间把两个插件的类型分开。

## 变换

`x`、`y` 和 `z` 默认为 `0.0`。`rotate` 是内旋 x-y-z 欧拉旋转，单位为弧度，
默认 `[0, 0, 0]`；`scale` 是非均匀尺寸，默认 `[1, 1, 1]`，其中零和负值合法，
因为它们描述隐藏的与镜像的几何。两者取默认值时都不出现在序列化形式里，
所以旧文档原样往返。一个世界节点总会得到 `Transform`，无论是否声明：
一个没有它的实体在变换层级之外，传播会在它那里停住，它下面的一切都保持零全局变换、
画在原点，而且没有任何地方记下一行日志。界面节点正相反：Bevy 的 UI 给它们定位，
所以写在界面节点上的 `transform` 会被拒绝，而不是被静默忽略。

## 窗口与相机

在 `[window]` 里，`title` 默认取场景 id，`width` 与 `height` 默认 1280 乘 720
逻辑像素（都必须是正数），`resizable` 默认 true，`background` 默认取 Bevy 的清屏
颜色，写成十六进制字符串。`frame_rate` 默认 60，它并不给运行中的场景定速：
它把场景秒换算成按帧计时的轨道所读取的帧计数器。`[camera]` 缺省意味着一个平面场景。

| 字段 | 默认值 | 含义 |
| --- | --- | --- |
| `mode` | `"2d"` | `"2d"` 或 `"3d"`。 |
| `fov` | `45.0` | 垂直视场角，单位为度，取 `0..180`。 |
| `position`、`look_at` | `[0,0,0]` | 3D 相机不得看向它自己站着的那个点。 |
| `tonemapping`、`exposure` | 缺省 | 没有曲线；用 Bevy 的物理相机曝光。 |
| `lights` | `"default"` | `"scene"` 会放置每一盏灯，引擎就一盏也不加。 |
| `projection`、`orbit` | 透视、缺省 | 两者都在下文说明。 |
| `fog`、`skybox` | 缺省 | 距离雾；一切背后的一片天空。 |

`lights = "default"` 给一个 3D 场景加一盏 1,500 lux 的太阳灯和一盏 80 单位的补光灯；
`"scene"` 两样都不加，并清空 Bevy 的全局环境光槽位，而着色器读的正是这个槽位。
正交形式固定高度、让宽度随宽高比走，`near` 与 `far` 默认 `0.1` 和 `100.0`。
环绕形式让相机随场景时钟移动，所以 `render --at 2` 就是第二秒的那幅图；
`phase_degrees` 默认 `0.0`。环绕路径是 `(r·sinθ, r·sinθ, r·cosθ)`：x 和 y 都取
正弦，于是它是 `x = y` 平面上的一个圆，而不是一条距离恒定的环。这个怪癖是故意
复现的——被测量的那些 three.js 例子画的正是它。

```toml
projection = { kind = "orthographic", frustum_height = 50.0 }

[camera.orbit]
radius = 5.0
degrees_per_second = 6.0
```

## 离屏相机与资产

`[[cameras]]` 挂载的相机把同一个世界画进具名图像，而不是窗口里。id 是 slug，
在各项之间唯一；`mode` 默认 3D，2D 的离屏相机会被拒绝；`fov` 默认 45，`width`
与 `height` 默认 256。雾、色调映射和曝光取自主相机，除非该项自己写了。`layers`
可选地命名 `0..=15` 中 1 到 16 个渲染层，`render --target side` 以那一项自己的
尺寸读那一项的图像。

节点 `config` 里的路径——一个模型、一个字体、一段声音——相对于放着场景文档的目录，
而不是当前工作目录。资产服务器拒绝该根之外的绝对路径，所以一个场景无法够到自己
目录之外。`midori pack` 把文档点名的文件复制到一份烘焙过的副本旁边，
供一台没有作者那个目录的机器使用。

## 一个完整的例子

```toml
schema = 1
id = "two"
[window]
width = 640
background = "#0b1020"
[camera]
mode = "3d"
position = [0.0, 1.2, 5.4]
look_at = [0.0, 0.0, 0.0]
tonemapping = "none"
lights = "scene"
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
color = "#58a6ff"
[[nodes]]
id = "right"
kind = "model.gltf"
[nodes.transform]
x = 1.5
[nodes.config]
asset = "cube.glb"
color = "#f78166"
```

两个立方体都站在 `[nodes.transform]` 放它们的地方，`lights = "scene"` 让世界只被
场景自己放的灯照亮，引擎一盏也没加。存在哪些类型、哪些 `config` 键有含义，
由[插件一章](plugins.md)说。

另见：[插件](plugins.md) · [命令行](cli.md)
