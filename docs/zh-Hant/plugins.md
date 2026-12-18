# 外掛

一個外掛是固定場景設定其中一部分的解讀者。它隨附一份資訊清單，指名它擁有哪些
節點類別，引擎則把這些類別的每一個節點都交給它，原始設定一併附上。新增一項
能力就是新增一個外掛；引擎不變。

## 資訊清單

這個檔名是 `akivili.plugin.toml`，一份 schema 為 1 的 akivili 外掛資訊清單，
規則也是 akivili 的：`schema` 必須是 `1`，`id` 要符合 `^[a-z0-9][a-z0-9-]*$`
且在一個登錄表裡唯一，`version` 是 SemVer，`provider` 不得為空，`title_i18n`
與 `description_i18n` 的語系鍵也不得為空。這個 crate 沒有型別化的鍵——akivili
自己的 `[[resources]]`、`[[agents]]`、`capabilities`——原樣保留而不是拒絕，
所以這份資訊清單仍可被 akivili 宿主載入。

midori 加上的只有一個區段：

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

一個類別宣告帶有三個欄位。`kind` 是場景節點寫下的名字，至少要有兩段以點分隔的
slug；`summary` 是給列表用的一句話，不得為空；`space` 是 `world` 或
`interface`，預設為 `world`。這個區段至少要指名一個類別，一個類別不得在同一份
資訊清單裡出現兩次，兩個外掛不得認領同一個類別。

`form` 是一個只有一項的封閉詞彙表：`"scene.native"`，也就是編譯進二進位檔的
外掛。`"wasm.component"` 是 akivili 的動態形式，會被拒絕並附上說明——它是規畫
中的路徑，不是已支援的路徑。

## 契約

`ScenePlugin` 有兩個必須實作的方法，以及五個帶有預設實作的方法。

| 方法 | 它做什麼 |
| --- | --- |
| `manifest` | 指名外掛擁有之類別的資訊清單。 |
| `mount` | 渲染它所擁有類別的一個節點；以 `MountError` 拒絕它。 |
| `refresh` | 把變更過的 `config` 套用到它所在的節點，或要求重新掛載。 |
| `build` | 在場景掛載之前，加入外掛的執行期系統，只加一次。 |
| `files` | 節點的 `(config key, path)` 配對，供內容管線使用。 |
| `owns` | 外掛是否擁有某個類別，答案來自它的資訊清單。 |
| `title` | 外掛在某個語系下的標題，取不到就退回描述，再退回 id。 |

對於外掛擁有的類別，`mount` 會對每個節點執行一次。外掛讀取節點的 `config`——
內容不對時以 `MountError` 拒絕該節點——透過 `MountCtx::insert` 加入元件，也可以
透過 `MountCtx::with_children` 在節點底下生成自己的實體。從不呼叫
`mount_children` 的外掛，其節點的場景子節點會替它掛載成節點實體的子實體；呼叫
了它的外掛則接手，只有它掛載的東西會被掛載。

當一個一邊顯示一邊被編輯的場景，其中有節點的 `config` 變更時，`refresh` 會
執行。節點保留它的實體、它的變換與它的子節點；外掛替換它放上去的東西並回傳
`Refreshed::Applied`，或者說 `NeedsMount`，該節點就會重新掛載。預設是
`NeedsMount`：永遠正確，只是比較不平穩。

`files` 原樣回傳寫下的路徑，相對於場景自己的目錄。外掛生成的一切都必須掛在
節點實體底下：一邊顯示一邊被編輯的場景，每次變更之後都會被取出並重新掛載，取出
的就是節點實體與它底下的一切，所以一個鬆散生成到世界裡的實體會比它的節點活得
久。不是實體的狀態——一個聲音、一個控制代碼、一筆資源裡的項目——由外掛在它的
節點離開時釋放，透過 `RemovedComponents<SceneNodeRef>`。

## 兩個空間

類別會宣告一個 `space`，而單憑這個空間就決定分派器如何把節點依附到它的父節點。

| 節點 | 父節點 | 依附方式 |
| --- | --- | --- |
| 世界 | 世界，或場景根 | `ChildOf`——它繼承變換 |
| 介面 | 介面 | `ChildOf`——UI 樹裡的一棵 UI 樹 |
| 介面 | 世界，或場景根 | 什麼都不用：當作 UI 根掛載 |
| 世界 | 介面 | 拒絕 |

第三列是 Bevy 對 UI 樹的要求：它的根是一個沒有父節點的 `Node`，而掛在別的東西
底下的 `Node` 永遠不會被排版。分派器會把這樣的節點抬到最上層，並把它在文件裡
被寫下的位置記進 `SceneParent`。第四列被拒絕，是因為介面節點沒有變換可以拿來
擺放子節點；寫在它上面的 `transform` 也因為同一個理由被拒絕。

被拒絕的節點不會中止整個場景：錯誤被記錄下來，該節點與寫在它底下的一切都被
略過，掛載繼續處理它的兄弟節點——所以作者一趟就能看到每一個問題，而每一則訊息
都說明它連帶拿走文件的多大一部分。

## 變換屬於分派器

分派器把 `[nodes.transform]` 寫到節點實體上，文件沒寫時就寫單位變換。外掛不得
覆寫它：在節點上寫 `Transform::from_scale(..)` 會清掉它的平移，每個模型於是都
站在原點，畫面看起來就像「它們只畫了一個」。縮放屬於攜帶資產的那個子實體；
平移屬於節點。

## 外掛可以依賴什麼

官方外掛依賴 `midori-plugin` 與 Bevy，再加上契約自己的設定型別所建立在的 crate
——`serde`、`thiserror`，以及 `rapier3d`，後者是給那個工作就是跑一個物理引擎的
物理外掛用的。它不得依賴引擎、CLI、場景 crate 或另一個外掛。根 crate 的測試用 TOML 剖析器讀取
每一個 `packages/*/Cargo.toml` 並強制這份清單：界線是事實，而不是慣例。

## 官方那一組

八個外掛擁有二十二個類別。

| 外掛 | 類別 | 它解讀什麼 |
| --- | --- | --- |
| `midori-ui` | `ui.node`, `ui.text` | 介面空間裡的 Flexbox 容器與文字串。 |
| `midori-shape` | `shape.rect` | 一個填滿的軸對齊矩形，以 Bevy sprite 呈現。 |
| `midori-model` | `model.gltf` | 世界空間裡的一項 glTF 資產，可以染色，或照原樣畫；檔案自帶的動畫片段也會依場景時鐘播放。 |
| `midori-light` | 八種 `light.*` 類別 | 場景自己擺放的燈。 |
| `midori-anim` | `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm` | 單一軸或三軸同時的關鍵影格 —— 線性、平滑（three.js 的三次樣條）或離散；一條具名狀態的時間軸。 |
| `midori-sound` | `sound.bus`, `sound.wav` | 一組具名的聲音；從某一刻開始的一段 WAV。 |
| `midori-physics` | `physics.world`, `physics.body` | 重力與步長；一個帶有質量的形狀。 |
| `midori-particles` | `particles.field` | 影格遲到時會變稀疏的粒子場。 |

這八個是 `light.ambient`、`light.directional`、`light.environment`、
`light.headlight`、`light.hemisphere`、`light.point`、`light.rect` 與
`light.spot`。只有 `ui.node` 與 `ui.text` 宣告 `space = "interface"`；其他每
一個類別都在世界空間裡。`midori plugins` 從資訊清單印出這張表，
`midori validate` 則為每個節點指名擁有它的外掛。

另見：[場景文件](scene-document.md) · [每個 crate 被允許知道什麼](architecture.md)
