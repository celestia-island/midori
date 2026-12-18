<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>محرّك مشاهد: المشهد ملف إعداد، والملحقات تفسّره، وBevy يرسمه</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](../../LICENSE)

</div>

<br />

<div align="center">

[简体中文](../zh-Hans/README.md) · [繁體中文](../zh-Hant/README.md) · [日本語](../ja/README.md) · [한국어](../ko/README.md) · [Français](../fr/README.md) · [Español](../es/README.md) · [Русский](../ru/README.md) · **العربية**

</div>

المشهد مستند TOML واحد. يسمّي عقدًا؛ وكل عقدة تقول أي نوع من الأشياء هي؛
والملحق الذي يملك ذلك النوع يقرأ الإعداد المكتوب على العقدة ويرسمه
بـ [Bevy](https://bevyengine.org/). يقرأ المحرّك المغلّف، ويجد الملحق، ويسلّم
العقدة إليه — ولا يعرف أبدًا ما هو النموذج أو المصباح أو التسمية النصية.

فإضافة قدرة لا تعني تعديل المحرّك. تعني إضافة ملحق: بيان يعلن أنواع العقد
التي يفسّرها، ونوع يقرأ تلك العقد. والميزات الرسمية ملحقات أيضًا؛ ولا يحظى
المحرّك بأي حالات خاصة.

## مشهد كامل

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
  text = "لم يُخطَّط أي شيء هنا في Rust."
  size = 48
  color = "#e6edf3"
```

مفاتيح المغلّف في العقدة هي بالضبط `id` و`kind` و`transform` و`config`
(إضافة إلى `children`). وكل ما عدا ذلك يُرفض، فلا يمكن أبدًا أن يُقرأ خطأ
إملائي على أنه إعداد ملحق — ولا يمكن لإعداد الملحق أن يحجب المغلّف.

## ما يُشحن

| الطبقة | الحِزم |
| --- | --- |
| العقد | `midori-scene` (مغلّف المستند)، `midori-plugin` (البيان، السجل، الموزّع) |
| التشغيل | `midori-engine` (توصيل Bevy)، `midori-cli` (الملف التنفيذي `midori`)، `midori-audio` (ساعة الصوت)، `midori-mcp` (بروتوكول على مستوى الكائن) |
| الملحقات الرسمية | `midori-ui`، `midori-shape`، `midori-model`، `midori-light`، `midori-anim`، `midori-sound`، `midori-physics`، `midori-particles` |

ثمانية ملحقات تفسّر اثنين وعشرين نوعًا من العقد: `ui.node`، `ui.text`، `shape.rect`،
`model.gltf`، وأنواع `light.*` الثمانية، و`anim.track`، و`anim.vector`، و`anim.rotation`، و`anim.morph`، و`anim.fsm`، و`sound.wav`،
و`sound.bus`، و`physics.world`، و`physics.body`، و`particles.field`.

## بدء سريع

```bash
cargo run -- validate scenes/hello.toml               # تحليل وفحص، بلا نافذة
cargo run -- plugins                                  # الأنواع ومن يملكها
cargo run -- run scenes/hello.toml                    # افتح نافذة وقُدها
cargo run -- render scenes/hello.toml --out hello.png # إطار ساكن، بلا خادم عرض
```

يرسم `render` في نسيج بدلًا من نافذة، فلا يحتاج إلى خادم عرض ولا إلى سطح
Vulkan. المشاهد تحت `scenes/` هي الأمثلة؛ وتلك التي تجاور ملف `*.still.toml`
هي التي تتحقق منها مسارات الاختبار بكسلًا بكسلًا.

## الحالة

المحرّك وعقد الملحق والملحقات الرسمية تعمل: مشاهد الأمثلة تُرسم، وعميل MCP
يستطيع تعديل مشهد قيد التشغيل كائنًا كائنًا، وساعة الصوت تضبط إيقاع الإطارات
من عينات حقيقية، ومسارات الحركة تُقاد بثواني المشهد لا بزمن الحائط،
ومسار الفيزياء قابل لإعادة الإنتاج بتًا بتًا عبر التشغيلات.

وما ليس موجودًا بعد، يُقال صراحة: لا يوجد تحميل لملحقات طرف ثالث في وقت
التشغيل (المجموعة الرسمية مُصرَّفة داخل الملف التنفيذي)؛ أما `midori-mcp` فهو
مستقل عن النقل — إذ يخدمه الملف التنفيذي عبر المدخل والمخرج القياسيين، وأي
نقل آخر هو شأن المضيف؛ وتدرُّج حساب GPU متوقف لا مُشحَن. والقائمة الكاملة في
[التوثيق](./README.md).

## التوثيق

- [مستندات المشهد](./scene-document.md) — مخطط TOML وما يضمنه المغلّف
- [الملحقات](./plugins.md) — البيان والعقد وقواعد الموزّع
- [CLI](./cli.md) — كل أمر فرعي وكل رمز خروج
- [MCP](./mcp.md) — البروتوكول على مستوى الكائن الذي يعدّل العميل المشهد عبره
- [البنية](./architecture.md) — ما يُسمح لكل حِزمة بأن تعرفه
- [التحقق](./verification.md) — لماذا توجد الإطارات الساكنة ومقارنات البكسل

اسم midori مأخوذ من **Midori Saiba** (才羽ミドリ) من قسم Millennium
لتطوير الألعاب في *Blue Archive* — النادي الذي يمثّله المشروع الشقيق aris
بالفعل. فإن كان aris هو ما يجعل العالم موجودًا، فmidori هو ما يرسمه،
ويسلّم القلم لمن يريد أن يرسم عالمه.

## الترخيص

SySL 1.0 — انظر [LICENSE](../../LICENSE).
