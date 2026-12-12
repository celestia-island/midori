# 場景文件

一個場景就是一份 TOML 文件。`midori-scene` 擁有封套：綱要編號、場景 id、一個
可有可無的視窗、一台相機、離屏相機，以及一棵節點樹。一個節點*代表什麼*，屬於
擁有它那個類別的外掛。

## 文件

頂層恰好六個鍵；其他任何東西都是剖析錯誤，而錯誤訊息會把這六個鍵列出來。
`schema` 與 `id` 必填，其餘預設為不存在或空。`id` 是一個 slug
（`^[a-z0-9][a-z0-9-]*$`）。`window` 說明視窗怎麼建立，`camera` 說明場景怎麼
被看，`cameras` 指名離屏視圖，`nodes` 裝著根節點。空的 `nodes` 陣列是一個
問題，而不是一個合法場景——除非相機宣告了天空盒，那本身就已經是一張圖。

`schema` 必須是 `1`。其他任何值都會被拒絕，並附上這個訊息：
`unsupported schema 2 (this engine speaks schema 1)`。這個數字是一道向前相容的
絆線，所以舊引擎會拒絕較新的文件，而不是忽略它看不懂的鍵。

## 節點封套

```toml
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
```

只允許 `id`、`kind`、`transform`、`config` 與 `children`。第六個鍵會讓剖析
失敗，訊息是 `unknown field … expected one of …`，所以錯字永遠不會被誤認為
外掛設定，外掛設定也永遠不會遮蔽封套鍵。`config` 原樣送達外掛。`id` 在整棵
樹裡唯一；`kind` 至少要有兩段以點分隔的 slug，命名空間則把兩個外掛的類別
隔開。

## 變換

`x`、`y` 與 `z` 預設為 `0.0`。`rotate` 是以弧度表示的內在 x-y-z 歐拉旋轉，
預設 `[0, 0, 0]`；`scale` 是非等比的大小，預設 `[1, 1, 1]`，其中零與負值合法，
因為它們描述的是隱藏與鏡射的幾何。兩者在取預設值時都不會出現在序列化形式裡，
所以較舊的文件可以原樣往返。
世界節點一定會拿到一個 `Transform`，不論有沒有宣告：沒有這個元件的實體落在
變換階層之外，傳遞於是停在它身上，它底下的一切都保持零全域變換、畫在原點，
而且不會有任何一行日誌。介面節點恰好相反：Bevy 的 UI 負責定位，所以寫在它上面
的 `transform` 會被拒絕，而不是被默默忽略。

## 視窗與相機

在 `[window]` 裡，`title` 預設為場景 id，`width` 與 `height` 預設為 1280 乘 720
邏輯像素（兩者都必須為正），`resizable` 預設為 true，`background` 預設為 Bevy
的清除色，以十六進位字串表示。`frame_rate` 預設為 60，並不為執行中的場景定
步調：它把場景秒數換算成影格計數，供以影格為時鐘的軌道讀取。`[camera]`
不存在，表示這是一個平面場景。

| 欄位 | 預設值 | 意義 |
| --- | --- | --- |
| `mode` | `"2d"` | `"2d"` 或 `"3d"`。 |
| `fov` | `45.0` | 垂直視野，以度為單位，`0..180`。 |
| `position`, `look_at` | `[0,0,0]` | 3D 相機不得看著它自己站的那一點。 |
| `tonemapping`, `exposure` | 不存在 | 沒有曲線；Bevy 的實體相機曝光。 |
| `lights` | `"default"` | `"scene"` 由場景擺放每一盞燈，所以引擎不添加任何燈。 |
| `projection`, `orbit` | 透視、不存在 | 兩者都在下面說明。 |
| `fog`, `skybox` | 不存在 | 距離霧；一切事物背後的天空。 |

`lights = "default"` 會為 3D 場景加一顆 1,500 lux 的太陽與一盞 80 單位的補光；
`"scene"` 兩者都不加，並清空 Bevy 的全域環境光槽，而著色器讀的就是那個槽。
正交形式固定高度，讓寬度隨長寬比走，`near` 與 `far` 分別預設為 `0.1` 與
`100.0`。軌道形式依場景時鐘移動相機，所以 `render --at 2` 是第二秒的畫面；
`phase_degrees` 預設為 `0.0`。軌道路徑是 `(r·sinθ, r·sinθ, r·cosθ)`：x 與 y 都
取正弦，那是在 `x = y` 平面上的一個圓，而不是等距的環。這個怪癖是刻意重現的
——被量測的那些 three.js 範例畫的就是這樣。

```toml
projection = { kind = "orthographic", frustum_height = 50.0 }

[camera.orbit]
radius = 5.0
degrees_per_second = 6.0
```

## 離屏相機與資產

`[[cameras]]` 掛載的相機會把同一個世界畫進具名的影像，而不是畫進視窗。id 是一
個 slug，在這些項目之間唯一；`mode` 預設為 3D，2D 的離屏相機會被拒絕；`fov`
預設為 45，`width` 與 `height` 預設為 256。霧、色調映射與曝光來自主相機，除非
該項目自己寫了。`layers` 可以指名 1 到 16 個 `0..=15` 範圍內的算繪層，
`render --target side` 會以該項目自己的尺寸讀取該項目的影像。

節點 `config` 裡的路徑——一個模型、一個字型、一個聲音——相對於存放場景文件的
那個目錄，而不是相對於工作目錄。資產伺服器會拒絕該根目錄之外的絕對路徑，所以
場景伸不出自己的目錄。`midori pack` 會把文件指名的檔案複製到一份烘焙過的文件
副本旁邊，給沒有作者那份目錄的機器用。

## 一個完整的範例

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

兩個方塊都站在 `[nodes.transform]` 放的位置，而 `lights = "scene"` 讓世界裡沒有
任何引擎加進來的光。哪些類別存在、哪些 `config` 鍵有意義，由
[外掛一章](plugins.md)來說。

另見：[外掛](plugins.md) · [命令列](cli.md)
