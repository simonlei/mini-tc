# mini-tc 实现笔记

给维护者看的实现决策、测量数据和踩过的坑。功能与用法见 [README.md](README.md)。

## 目录

- [启动](#启动)
- [预览](#预览)
- [视图、选中与键盘](#视图选中与键盘)
- [标签、历史与书签](#标签历史与书签)
- [复制、移动、拖拽与压缩](#复制移动拖拽与压缩)
- [搜索](#搜索)
- [重复文件](#重复文件)
- [删除与撤销](#删除与撤销)
- [批量重命名](#批量重命名)
- [文件属性与视频元数据](#文件属性与视频元数据)
- [字幕自动生成](#字幕自动生成)
- [配置落盘与窗口几何](#配置落盘与窗口几何)
- [开发环境](#开发环境)
- [前端测试](#前端测试)
- [后端测试](#后端测试)
- [本地发布构建](#本地发布构建)
  - [CI 上的 NSIS 工具链预取](#ci-上的-nsis-工具链预取)
- [目录结构](#目录结构)

## 启动

**启动屏。** splash 是 `index.html` 里的静态元素，冷启动时全屏 logo + 三点循环，几乎立刻绘制，加载在其下并行进行。它的职责是让等待可见，工作一完成就必须立刻让位。淡出条件是「展示时长 ≥ 250ms（防一闪）且左右两栏首次列目录都完成」，两者同时满足即淡出（250ms），另有 2500ms 硬兜底，避免慢目录或网络盘把用户留在加载页。

计时起点必须取 `index.html` 内联脚本里的 `__MINITC_SPLASH_SHOWN_AT__`，不能取 `main.js` 里的 `performance.now()`。后者比 splash 实际出现晚约 390ms（模块求值完才执行），MIN_SHOW 会在「早已显示」的基础上再加一段死等（实测白等约 160ms）。常量 `SPLASH_MIN_SHOW_MS` / `SPLASH_FADE_MS` / `SPLASH_MAX_SHOW_MS` 在 `src/main.js` 顶部。淡出时长由 JS 在运行时内联写入 `transitionDuration`，是单一真源；`index.html` 里的 CSS 只是兜底。

埋点里 `splash:fade-start` 的 note 是 `shown=…ms panels=N after-ready=…ms`。`after-ready` 才是调参依据：它表示数据全就绪后，用户还得盯着一个已完成的动画多久，应当恒为 0。`shown` 只是 splash 总显示时长。

**启动焦点。** 冷启动时窗口本来就拿着系统焦点，「窗口重新获得焦点」的处理器不会触发，曾导致 `document.activeElement` 一直停在 `<body>`：界面正常、目录也列好了，但 `↑` / `↓` / Enter / Tab 全无反应，直到用户手动点一行。现在 `main.js` 在 splash 真正移除时派发 `minitc:splash-removed`（`transitionend`，另有 `SPLASH_FADE_MS + 100ms` 兜底；`finishSplash` 幂等）。splash 的淡出门槛本来就是「两栏首次列目录都完成」，所以这一条信号同时代表恢复出来的活动 tab 已经上屏，不需要再维护第二套计数器。`App.vue` 的一次性 rAF 循环等这条信号 + `view-state.json` 读完，然后调用活动面板的 `focusList()`；判据在 `src/startupFocus.js`：窗口还没拿到系统焦点时 `focus()` 会被 WebView2 静默丢弃，所以要等而不是白试一次；焦点已在文件列表、正在输入、或焦点在预览区时立即收手；3200ms 超时、240 帧、8 次尝试是三道上界。哪一栏是「上次在用的」存在 `view-state.json` 的 `activePanel` 字段（每栏自己的活动 tab 早已在 `tabs-<id>.json` 里），读写都过 `normalizeActivePanel`，损坏的配置不会指向不存在的面板。退出时开着预览的场景仍以预览源面板为准 —— `restorePreview()` 后执行，会覆盖已恢复的活动面板，那才是用户当时在看的列表。

**启动耗时埋点。** `src/bootLog.js` + 后端 `boot_mark` / `boot_timings`。开发模式下 devtools 控制台打印两张 `console.table`（JS 阶段 / Rust 阶段，共用同一时钟）。Rust 侧另有 `[boot] ... ms` 逐行输出。`localStorage.setItem("minitc-boot-log", "off")` 可关闭。

**启动路径上的两处瘦身。** 实测大头是 Tauri 固有的 WebView2 `setup`。JS 侧能砍的主要是重复探测与无谓排序。

- **驱动器列表缓存。** 后端 `list_drives` 要遍历 A–Z，逐个 `Path::exists`，并对应答的卷调 `GetDiskFreeSpaceExW`（空光驱、断连网络盘可阻塞数百 ms）。左右两栏在 mount 和每次窗口重新获得焦点时都会各调一次，一次切窗就是 4 次走盘。现由后端 `OnceLock<Mutex<..>>` 缓存，TTL 2 秒。**锁要持跨越探测本身**：两栏的请求在同一 tick 发出，只包缓存检查的话，两者会双双 miss，各跑一遍全盘扫描。
- **`list_directory` 不再排序。** 前端 `sortedEntries` 对除 `found`（搜索顺序，仅搜索结果伪目录有意义）外的所有列都会重排，后端排的序必被丢弃。那个比较器每次比较要 `to_lowercase()` 两次，等于 O(n log n) 次堆分配，故直接删掉。
- **不要把 9 次 `load_config` 合并成 1 次 `load_configs`。** 曾实现并实测为负优化。配置总量约 4 KB，瓶颈是 IPC 往返：合并后的单次调用要 57ms，被它替代的 9 次并行单文件调用每个只要约 14ms。把 9 次并行排到 1 道屏障后面，等于让页面上最慢的东西变成那道屏障。这个量级下并行独立优于批量串行。
- `list_directory` 每条目 stat 两次（改为 `entry.metadata()`）在实现递归搜索时已顺带修掉。

## 预览

### 后缀 → 预览方式的映射

`src/previewExtensions.js` 是唯一的数据源（五种类型：text / image / video / pdf / doc，各自一份可编辑后缀数组），`src/previewConfig.js` 是它的 reactive 单例 + 落盘。以前后缀表散在 `App.vue`、`FilePreview.vue`、`FileList.vue`、`SearchDialog.vue` 四处，只有文本那份可配置；加一个后缀要改四个文件，漏一处就是「设置里加了但预览不生效」。现在四个消费点全部调 `previewKindOf()`，没有本地副本。

**硬约束：一个后缀只能属于一种预览方式。** 四处独立兜底：① `addExtToType()` 拒绝跨类型占用并报出占用方；② `applyPreviewMapping()` 拒绝应用有冲突的快照；③ `savePreviewExtConfig()` 拒绝落盘有冲突的映射；④ `normalizeMapping()` 在读配置时按 `PREVIEW_TYPES` 顺序去重，`classifyExt()` 即便拿到脏数据也只返回第一个命中。手改配置文件不会让两个渲染器抢同一个文件。

配置落在 `~/.minitc/preview-extensions.json`（`{ version: 2, types: {...} }`）。旧的 `text-preview-extensions.json` 只作迁移输入：数组是「用户增量」格式要与内置取并集，`{ext:bool}` 是全量格式；新文件存在时旧文件不再生效。`""` 是合法键，代表无后缀文件（「按文本预览」按钮写入的哨兵），序列化与 UI 都要保留它。HEIC / mammoth 只是 image / doc **类型内部**的渲染策略，不是第六、第七种预览类型。

### 图片缩放

长图（微信截图动辄 572×7191）在旧的 `max-width/max-height:100%` 下被压到几像素宽 —— 整张图只剩一条线。缩放的比例一律相对**原始像素**，`1` = 100% = 原始大小，**封顶**（`imageZoom.js` 的 `MAX_SCALE`）：再往上只是插值放大，看不到新信息，只有糊。

**算术全在 `src/imageZoom.js`**（纯函数，node 可直接 import），组件只负责「量尺寸」和「写样式」。同一语义的实现不许出现第二份。

**档位是固定的（25% / 50% / 75% / 100%），不是连续倍率。** 长图在窄面板里「适应窗口」只有 8%，从那里按倍率爬到 100% 要按十几次；固定档位四步就到，且每一档都能预期。需要更细的粒度用 `Ctrl+滚轮`（连续缩放）。

**缩放锚点要补偿，否则长图一放大，光标附近的内容就跳走了。** `anchorScroll()` 的推导：光标压在图片的哪个相对位置上 `f = (cursor.x - before.left) / before.width`；缩放后这个源像素落在 `after.left + f * after.width`；要它仍停在光标处，新的滚动量 = `(after.left + scroll) + f * after.width - cursor.x`。⚠️ `scroll` 必须是**测量 after 那一刻**的值 —— 内容尺寸变了，浏览器可能已把滚动量夹到新范围内。

**居中不用 flex 的 `margin:auto` / `justify-content:center`。** 那套在内容溢出容器时会让溢出的**起始侧**滚不到（长图的顶部/左侧够不着，这是 flex 居中的经典坑）。这里自己算：显示尺寸比可视区小就居中，大了就贴边（0 偏移），两头都够得着。同理，滚动容器 `.image-scroll` 也不能是 flex 容器。

**「适应窗口」与「放大」共用同一套 px 几何**（`geometryFor()` 统一算尺寸与居中偏移），否则两档之间的衔接处会差一截、锚点补偿也就对不上。适应档额外保留 `max-width/max-height:100%` 兜底：万一测量晚了一帧，也不会溢出长出一条多余的滚动条。

**兜底那一帧必须与最终帧画出同一幅画面，否则用户会看到跳动。** 几何要等两样东西：天然像素（只有 `<img>` 的 `load` 事件才知道）与可视区尺寸（要量过一次容器）；在那之前图片走 CSS 兜底（画框上的 `.fallback` 类，几何算不出来时加上）。

⚠️ 兜底**只能封顶、不能放大**：用 `max-width/max-height:100%`（盒尺寸交给图片自身，`width:auto; height:auto`）。小图保持 1:1（= fit 档的尺寸），大图按比例缩到刚好装下（也是 fit 档的尺寸）—— 两种都与 fit 档（同样尺寸、同样居中 margin）画出同一幅画面，图片一解码出来就在最终位置上。

⚠️⚠️ **兜底不能用 `object-fit:contain`**：contain 会**放大**小图并把它铺满盒子（Chromium 157 实测：10×10 的图在 200×200 盒子里被画成 200×200，角落像素是图的红而不是底色）。于是比面板小的图会「先占满面板、再缩回 1:1」—— 用户报的视觉残留。上一版兜底（`width/height:100%` + contain）就是栽在这个前提上：注释里写着「contain does not upscale」，**是错的**（`object-fit: scale-down` 这个取值的存在本身就说明 contain 会放大；scale-down 才是「contain 但不放大」，但它要 Safari 15.4+，所以这里用 max-*）。

⚠️ 也别把图片**藏起来**等几何就绪（`visibility:hidden` + 一个 `imageReady` 标志）：那样虽然不跳，但用户要多等一到两帧才看到图，切换图片明显变慢。兜底画对了就不用藏。判据：`scripts/image-zoom-check.mjs` 的 7b 小节（静态：兜底必须是 max-* + `width/height:auto`，不得 contain、不得藏图，且兜底态要真的接在 `geometryPending` 上）+ `scripts/image-zoom-behavior-check.mjs` 的第 7 节（行为：**长图与小图两个场景**下，兜底的显示尺寸与左/上边缘 == fit 档的内联尺寸与居中 margin，±1px，且兜底不放大）。变异臂 31 条全中。

**键盘快捷键登记在 `src/shortcuts.js`**（`image.*` 作用域），组件用 `matches()` + `markHandled()` 认领 —— 与视频预览同一套做法（window 捕获阶段）。⚠️ 键名必须与 `eventKeyName` 的产出**完全一致**：`CODE_KEYS` 把 `Equal` 映成 `"="`、`Minus` 映成 `"-"`、数字键落到 `e.key`（`"0"` / `"1"`）。写成 `"Ctrl+Equal"` 这种物理键名会永远匹配不上，**而且不报错** —— 快捷键静默失效，最难查的一类 bug。

⚠️ 这个组件同时渲染文本 / PDF / Word，`image.*` 的命令**只在图片预览时**认领（`previewType !== "image"` 直接返回），否则按 `Ctrl+=` 会误伤别的预览。

⚠️ **模板的 `ref="X"` 必须和 `<script setup>` 里声明的变量名完全一致。** Vue 3 的 `<script setup>` 是按**变量名**绑定模板 ref 的：名字对不上时 ref 恒为 `null`，**不报任何错**（没 warning、没异常、控制台干净）。踩过的坑：模板写 `ref="imageScrollRef"`、脚本声明 `imgScrollRef` —— 于是一个 `null` 引出三个用户可见症状：`measureView()` 量不到容器 → `viewSize` 永远 `{0,0}` → 图片没有显式宽高也没有居中 margin（贴左上角）；`fitScale` 退化成 `1` →「1:1」按钮永远处于已激活态、点击无反应；滚轮里 `if (!el) return` → `Ctrl+滚轮` 完全没反应。**编译能过、类型检查能过、单测能过，只有真机点一下才发现不对。**

这类失效靠人眼看不住，所以有两条判据守着：`scripts/template-ref-check.mjs`（全项目 `.vue` 扫描：每个静态 `ref="X"` 都要有同名 `ref()` 声明；`:ref="fn"` 是函数 ref，不校验）+ `scripts/image-zoom-behavior-check.mjs`（把组件里那段缩放代码**原样抽出来**塞进 jsdom 的真 DOM 里跑，验证「量尺寸 → 居中 → 缩放 → 滚轮」整条链真的通）。静态断言防「写错」，行为断言防「接不上」；后者还带一条**对照臂**（把 ref 置 null 复现事故现场），确认前面那些断言不是恒真。

### 图片旋转

预览标题栏右侧的「左转 / 右转」把图片转 90°。**只影响显示**：不写文件、不改 EXIF、不落盘 —— 关掉预览就复原，换文件时角度复位（与缩放档一起）。

**算术全在 `src/imageRotate.js`**（纯函数）：`normalizeRotation()`（规整到 0/90/180/270）、`rotateStep()`（走一步）、`rotatedSize()`（旋转后的**占位**尺寸）、`angleLabel()`（270° 显示成 `-90°`）。角度约定跟 CSS 一致 —— **正角度 = 顺时针**，所以「右转」= +90°、「左转」= −90°。

⚠️ **三个尺寸各司其职，别混**（`geometryFor()` 的返回值）：
- `pw/ph` —— **画面本体**（未旋转比例）的显示尺寸，写在图片元素上；
- `w/h` —— 旋转后的**占位**（用户看到的那个框），写在画框 `.image-frame` 上；
- `mx/my` —— 占位在可视区里的居中偏移。

90°/270° 时 `w/h` 与 `pw/ph` 互换。于是 DOM 上是**两层**：`.image-frame` 承担布局与滚动范围（尺寸 = 旋转后的占位），里面的 `.preview-image` 保持自己的未旋转比例、用 `transform: rotate()` 整体转起来。

⚠️ **「适应窗口」必须按旋转后的占位算**，否则一张 572×7191 的竖图转 90° 后占位变成 7191×572，仍按竖图算就会横着溢出面板。同理居中偏移也按占位算。

⚠️ **缩放比例相对原始像素，旋转不改变它** —— 转一下不该让画面变糊。所以画面本体的尺寸只跟缩放有关，与角度无关。

快捷键是 `Ctrl+←` / `Ctrl+→`（`image.rotateLeft` / `image.rotateRight`）。⚠️ **不用裸方向键**：裸方向键在文件列表里是上下移动，预览开着时抢走它会让列表没法翻；也不用 `Ctrl+[` / `Ctrl+]`（WebView 里 `Ctrl+[` 是「后退」类绑定，且 `[` `]` 要按 Shift）。

判据：`scripts/image-rotate-check.mjs`（纯函数真值表 + 静态接线 + 「不许写盘」断言）+ `scripts/image-rotate-mutation.mjs`（21 个变异臂，逐个确认断言有分辨力）+ `scripts/image-rotate-behavior-check.mjs`（把组件里那段几何与旋转代码**原样抽出来**塞进 jsdom 跑，验证「角度变了 → transform 真的落到 DOM 上 → 占位与 `rotatedSize` 一致 → 居中偏移对得上」）。

### 图片拖动平移

放大之后可以直接**按住图片拖动**来平移画面（Windows 照片查看器 / Photoshop 的手势；触控板上更是同一套肌肉记忆）。判定与算术都在 `src/imageDrag.js`（纯函数，node 可直接 import）：

- **`dragStarted(dx, dy)`** —— 位移**超过阈值**（4px）才算「在拖」，否则一次普通点击会被吃掉。用**欧氏距离**而不是逐轴比较：斜着拖（两轴都动一点）也该算拖，逐轴比较会把它判成没拖，手感很黏；而且逐轴还有更糟的后果 —— 横向差 3px、纵向差 50px 时，按逐轴会判「在拖」，可用户主观上是竖着拖了一下，那 3px 的横向抖动不该被当成意图。
- **`dragScroll({...})`** —— 语义是**图片跟着指针走**（抓图拖动的那只手）：指针往右移 10px，图片也往右移 10px，也就是内容往左移，所以滚动量要**减**去位移。返回值**不夹制** —— 夹制交给浏览器（`scrollLeft` 天然被夹在 `[0, maxScroll]` 内），自己再夹一遍就要维护第二份「最大值怎么算」的判断，而那个判断依赖布局，纯逻辑模块里算不出来。
- **`canDrag({...})`** —— 内容没溢出可视区时拖不动（此时图片整张都在视野里，拖了也没地方去，也不该抢走「点一下」的行为）。它同时决定光标：可拖时给 `grab`，拖动中给 `grabbing`。

手势走 **Pointer Events**（`pointerdown` / `pointermove` / `pointerup`），与 `src/tabDrag.js` 的标签页排序同一套 —— 项目里的文件拖放与标签排序都已经走 pointer 事件，不引入第三种手势通道。几个必须处理的细节：

- **禁掉图片的原生拖拽**（`-webkit-user-drag: none`）：原生 drag 一旦启动，`pointermove` 就不归我们了，手势直接断掉。
- **手势与状态变更不并行**：缩放（`applyZoom`）、换文件（`resetZoom`）、适应窗口（`zoomFit`）、组件卸载（`onBeforeUnmount`）都要 `endImageDrag()` —— 这些操作会改内容尺寸或滚动量，正在拖的基准（起点滚动量）就失效了。
- **只认主键**（`e.button !== 0` 直接返回）：中键是粘贴到目录，右键是菜单。
- **监听器必须成对增删**：漏删 `pointermove` / `pointerup` / `pointercancel` = `window` 一直吊着整个组件作用域（与 `onBeforeUnmount` 里那句注释同一类泄漏）。

⚠️ **几何计算只有一处**（`geometryFor()` → `imageGeometry`）：`frameStyle`（画框的占位与居中偏移）、`pictureStyle`（画面本体的尺寸与 transform）与 `contentSize`（判断能不能拖的内容总尺寸）都从它派生。同一语义两份实现必然分叉 —— 曾经 `contentSize` 把那段抄了一遍，结果 `image-zoom` 变异臂里「居中偏移算错」那个变异命中 **2 处**、注入不进去（`anchor found: 2` → 变异没注入 → 套件报 `1 missed`）。抽出 `imageGeometry` 之后这个变异才恢复成 `22 caught / 0 missed`。

判据：`scripts/image-drag-check.mjs`（纯逻辑真值表 + 静态接线，60 条）、`scripts/image-drag-mutation.mjs`（19 个变异全被抓住）、`scripts/image-drag-behavior-check.mjs`（把拖动代码**原样抽出来**塞进 jsdom，用真的 PointerEvent 驱动，验证「按下 → 移动 → 松手」后滚动量真的变了）。

### HEIC / HEIF

WebView2 没有原生 HEIC 解码器，走 `src/heicDecoder.js` + `src/heicDecode.worker.js`。Worker 里用 libheif 的 WebAssembly 版解码成 RGBA，主线程再 canvas 编成 JPEG 交给 `<img>`，图上标注「已转换为 JPEG」。wasm 约 2 MB，按需加载（`?worker` 导入 + `optimizeDeps.include` 登记），启动不受影响。两道上限：单文件 60 MB、解码后 5000 万像素（12MP 手机照片约需 48.8 MB RGBA 缓冲）。

**像素上限必须在 Worker 里 `display()` 之前判断。** 原先上限在 `decodeHeic()` 返回之后才检查，那时 `display()` 早已跑完。实测一张 12240×16320 的文件先烧掉 4.4 s / 762 MB RGBA / 2.1 GB RSS，然后才弹「已跳过预览」。现在上限由 `heicDecoder.js` 的 `MAX_HEIC_PIXELS` 经 postMessage 传进 Worker，在分配像素缓冲前拦截。

**超大图回退到容器内嵌的缩小版。** 超限时先在容器里找同图的内嵌预览，找不到才拒绝。HEIC 的 grid 派生图会把这事变成刚需：主图是 N×M 个 tile 拼成的马赛克（每个 tile 是独立的隐藏 item），所以能出现「3 MB 文件装 200 MP」。实测 `P (3).HEIC` 有 768 个 512×512 tile 拼成 16320×12240（`irot` 转 90° 后显示 12240×16320），全量解码要 762 MB；改用 item 770 内嵌的 384×512 缩小版后，4.4 s / 762 MB 变成 56 ms / 0.8 MB。筛选条件：跳过 top-level id、跳过 hidden item（否则会取到拼图碎片）、跳过 `Exif/mime/uri`、像素数 ≥ 64K 且 ≤ 上限、长宽比与主图差 ≤ 2%（挡掉深度图 / alpha 平面），多候选取像素最多者，扫描上限 2048 个 item。命中降级时图上标注「原图 WxH 过大，已显示内嵌预览图」。

**多帧 HEIC。** 容器里有多个 top-level 图元时（连拍 / 序列 / Live Photo）走动画播放。`<canvas>` + `putImageData` 逐帧绘制，不用 `<img>`：换 src 会闪，且每帧泄漏一个 objectURL。首帧随初始解码一起返回；其余帧按需向 Worker 索取（`decodeHeicFrame(index)`），Worker 缓存已解析的容器（实测 19 ms/次）。帧率读每帧的 `heif_image_get_duration()`，真有时序就按真实速度播，文件完全没有时序数据时才回落 100 ms/帧。换文件与组件卸载都会停掉循环。

**循环令牌 `animToken` 必做。** `clearTimeout` 只能取消当前那个定时器。若某帧正在 `await` 解码，换文件时它回来后还会继续调 `decodeHeicFrame()`，对着 Worker 里已被替换的容器反复取帧，表现为方向键快速切文件后 canvas 自己乱跳。每次启停递增令牌，旧循环回来一比对即退出。帧解码失败时结束循环，避免卡在同一帧反复报错。

**不用 heic2any**（已移除）。它内嵌的是 emscripten asm.js 版 libheif，YUV→RGBA 转换跑在 JS 解释器上。实测 12MP 手机照片中位数：asm.js 1047 ms，wasm 422 ms。`libheif-js` 的 package.json `main` 指向的正是 asm.js 版（`libheif/libheif.js`），必须显式引 `libheif-wasm/libheif-bundle.mjs` 才拿到 wasm。

**耗时诊断。** 每次预览在 devtools 控制台打一张折叠表（`[heic] <文件名> <总耗时> ms`），分 `start / file-read / worker-decode / encoded / ready / painted`。`worker-decode` 的 note 里进一步拆出 `hevc=Xms`（比特流解码）和 `rgba=Yms`（颜色转换）。失败、翻页中断、超限中止也会补打（末行标 `failed` / `interrupted` / `aborted`）；多帧文件在 `ready` 步显示 `frame 1/N`。

**libheif-js 的 embind 调用约定（实测）。** 高层 `HeifDecoder.decode()` 拿到的 `HeifImage` 有 `.handle`（原生 handle）和 decoder 的 `.decoder`（`heif_context`），可直接调 `heif_item_get_item_type` / `heif_item_is_item_hidden` / `heif_js_context_get_image_handle(ctx,id)` / `heif_image_handle_release`。返回 struct 的函数分两类：`heif_context_read_from_memory(ctx, buf)`、`heif_context_has_sequence(ctx)` 这类已被 embind 封装，正常传参、返回 `{code, subcode, message}`；而 `heif_image_handle_get_image_tiling` / `decode_image_tile` 等裸导出必须自己 `_malloc` 传隐藏 sret 指针，再从 `HEAP32` 读。少传会静默返回垃圾值而不报错，极易误判成「API 不可用」。grid 分块解码走不通这条路，只能靠内嵌缩小版绕过。

**剩余慢点。** 换成 wasm 后 12MP 仍需约 420 ms，瓶颈仍是全尺寸 YUV420→RGBA。HEVC 比特流解码只占 2–10 ms。根治要靠降采样，但 libheif-js 的高层 API 不暴露尺寸参数（C API 有 `heif_image_scale_image`，在 embind 下调不通）。后端 Rust `libheif-rs` 有 `HeifDecodingOptions::max_width`，是后续方向。

### docx 与 CSP

docx 预览是本项目唯一的内容注入面，按不可信输入处理（`src/docxSanitize.js` + `tauri.conf.json` 的 `csp`）。mammoth 的输出经 `v-html` 进 webview，而 .docx 就是一包攻击者可选的 XML。在 Tauri 里同源导航等价于任意命令执行：`window.__TAURI_INTERNALS__` 在主框架所在源上一直可用，所以让 webview 导航到攻击者的 HTML 就等于拿到完整 IPC。

原先的净化是黑名单（只黑 `<script>` / `on*` / `javascript:` 前缀），`<a href="data:text/html,<script>…">` 原样保留。现在改为显式白名单（`ALLOWED_TAGS` / `ALLOWED_ATTR` 只放行 mammoth 的输出子集，`FORBID_TAGS` / `FORBID_ATTR` 再兜一层），交给 DOMPurify。

**`ALLOWED_URI_REGEXP` 不是最后一道关。** 实测 DOMPurify 3.4.17 在正则之后还有一条内建放行（`purify.es.mjs:2164`）：只要标签在 `DATA_URI_TAGS` 内，`src` / `href` / `xlink:href` 上的任意 `data:` 值都直接放行，而该内建集合包含 `img`。`<img src="data:text/html;base64,…">` 能活过一条明确拒绝 `data:` 的正则。`ADD_DATA_URI_TAGS` 经 `_resolveSetOption(..., { base: DEFAULT_DATA_URI_TAGS })` 是并集语义，传 `[]` 不会缩小集合。所以 `data:` 的判定自己做（`uponSanitizeAttribute` 钩子，且用完立刻摘掉——钩子挂在共享实例上，泄漏出去会放宽别处的 `sanitize()`）。

`data:` 只对 `img@src` 放行，且必须匹配 `data:image/(png|jpeg|jpg|gif|webp|bmp|x-icon);base64,`。`image/svg+xml` 不在内。判定前先剥掉 C0 控制字符：浏览器解析 scheme 时会忽略它们，`data:\ttext/html` 与 `java\tscript:` 都是活的绕过。

**CSP 是第二道防线**（`csp` + 单独的 `devCsp`，后者含 vite 的 `ws://localhost:5173`，否则 HMR 连不上）：`object-src 'none'`、`form-action 'none'`、`base-uri 'self'`，图片来源显式列出 asset 协议 / `blob:` / `data:`。Tauri 不会自动补 `ipc:` / `http://ipc.localhost`，漏一条会静默打死全部 IPC。

`script-src` 必须留 `'wasm-unsafe-eval'`：libheif 的 wasm 以 base64 内嵌并直接 `WebAssembly` 实例化，CSP 视同 eval，去掉这条 HEIC 预览直接坏。

测试：`scripts/docx-sanitize-check.mjs`（已挂进 `npm test`），33 个攻击载荷 + 结构断言 + CSP 配置守卫。带对照臂：同一批载荷过一遍旧黑名单实现，实测漏掉 17/33。

### 视频与窗口置顶

`mp4/webm/ogv/mov/m4v` 由 WebView 直接解码（字幕自动探测同目录 `srt/vtt/ass`、外挂字幕、±0.5s 偏移、倍速、音量记忆）。`mkv/avi/flv/wmv/rmvb` 无法解码时回退「用系统播放器打开」，HEVC/H.265 这种有声音没画面的情况也会识别并回退。进度条常驻，仅下方按钮行在播放 3 秒后收起。

预览时窗口置顶默认关闭。置顶是操作系统窗口级属性，浮起来的是整个 MiniTC 窗口，浏览器没有 API 能把单个 DOM 元素抬到其他程序窗口之上。置顶联动由一个 `watch` 驱动 `src/alwaysOnTop.js`（对上下曲、面板切换、自动连播、Esc 全部生效，做了状态去重与失败回滚），退出时强制还原。

通用设置页的配置项以声明式 schema 声明（`GeneralSettingsDialog.vue` 顶部的 `GROUPS` 数组，分组 + 行，行类型 `toggle` / `select`）。按 key 前缀分流存储：`view.*` 归 `viewState.js`（`~/.minitc/view-state.json`），其余归 `~/.minitc/app-config.json`。

## 视图、选中与键盘

**视图状态**在 `~/.minitc/view-state.json`，模块级单例 `src/viewState.js`，150ms 防抖写盘。除显示偏好与预览恢复外，还存 `activePanel`（上次活动的左/右栏，供启动焦点使用）；每栏的活动标签页另存各自的 `tabs-<id>.json`，两者分工，不重复存同一份状态。文件里带一个 `schemaVersion`（当前 2）：默认值改动时递增它，`sanitize()` 只认「由默认值已经一致的版本写出」的存储值，所以旧配置里存着的**旧默认值**不会把新默认值顶掉（v2 把 `showHidden` 的默认从「隐藏」翻成「显示」，旧文件里的 `false` 属于旧默认而非用户选择，故按新默认处理），并在启动时一次性回写升级后的文件。

- **隐藏文件。** 默认**显示**（点开头的名称，以及带隐藏 / 系统属性的文件），显示出来的隐藏项是半透明的；`Ctrl+H` 按栏切换。后端始终全量返回，过滤在前端做，所以上万项的目录切换也是瞬时的。左右栏独立。过滤会整体平移行号，选中集合按条目对象身份迁移到新列表，按下标迁移会把选中静默变成另一个文件。
- **列宽。** Name / Size / Type / Modified 四列表头可拖，双击手柄恢复默认。列宽左右栏共用。四列都是字面宽度，面板多出来的空间留成右侧空白。窗口缩小时 Size / Type / Modified 优先完整显示，文件名栏承担让步（缩窄 → 省略号 → 归零）；面板连三栏都放不下时，三栏才等比缩小（可读下限：Size 60 / Type 48 / Modified 96），并且 Name 先归零。这些是渲染时的临时调整，存储值不动。拖拽起始宽度取存储值，取实测宽度会让窗口缩小后的 Name 被永久卡在挤扁后的尺寸。
- **新标签默认排序**写在视图状态里。每个 tab 的排序存在自己的 `tabs-<id>.json` 里，改默认值不追溯重排已有 tab。
- **预览恢复。** 退出时开着预览则重启后恢复，并把源列表设为活动栏、重新选中该文件。「格式不支持」占位页不恢复。恢复会等两栏都完成首次列目录。
- 配置损坏时：列宽按上下限夹取，非有限值落回默认，排序列必须是已知键，损坏的 JSON 只丢该项。

**Tab 切换左右面板**只在焦点处于文件列表时生效。焦点在地址栏、过滤框、内联改名、对话框或右键菜单时，`Tab` 保持浏览器的原生焦点切换。

**输入法合成期间快捷键让路**，判据在 `src/keyboardText.js` 的 `isImeKeydown`。每个 keydown 处理器在调用 `matches()` 之前先问这个键归输入法还是归快捷键。`matches()` 用 `e.code` 拼组合键，不看合成状态。漏掉守卫时，实测 18 个 `list.*` 默认绑定都会在选词时触发（空格算目录大小、回车打开文件、退格返回上级，并且 `preventDefault()` 把上屏也掐掉）。守卫查两个信号：`e.isComposing` 与 `keyCode === 229`。前者不覆盖启动合成的那一下，后者不覆盖部分 IME 的另一种形状。拼音字母不会泄漏（字母的 `e.code` 是 `KeyN`，没有任何命令绑在裸字母上）。`onRenameBlur` 只查 `e.isComposing`（blur 事件没有 `keyCode`）。

**`Ctrl+A` 三态**，判据是 `classifySelectAll`：焦点在可编辑元素（`INPUT` / `TEXTAREA` / contenteditable）里交给浏览器；在文本预览正文里（`.preview-text`、`.preview-doc`，含鼠标划选）全选预览文本；其余情况全选文件。预览正文原先是纯展示的 `<pre>`，点击不产生焦点，`Ctrl+A` 会落到文件列表。现可聚焦（`tabindex="0"`），但守卫判的是元素类型与选区。`F5` / `Ctrl+M` 仍只避让内联改名输入框。

**选中态**按条目身份记住。排序或 `/` 过滤之后仍是同一个文件。被过滤掉或目录刷新后，选中态清空。改名（F2）进行中同样跟随条目。

## 标签、历史与书签

**多标签。** `Ctrl+T` 在当前活动面板按当前目录新开标签，`Ctrl+W` 关闭当前标签（仅剩一个时无操作），`Ctrl+Tab` / `Ctrl+Shift+Tab` 在该面板的标签之间环绕。四者在地址栏和过滤框里同样生效，执行后焦点交回文件列表。轮换成功时 toast 报出落点路径；只有一个标签时静默。左右栏互不影响。

**拖动标签页改顺序。** 顺序以前只能靠「关掉重开」来改，现在按住标签页就能拖。走 **Pointer Events** 而不是 HTML5 拖放：`dragDropEnabled` 为 `true`，应用内文件拖放已经改走 `tauri://drag-*` + `elementFromPoint` + 原生 `startNativeDrag`，HTML5 的 `dragover` / `drop` 通道已被弃用。起手 `pointerdown`（跳过关闭按钮与非左键），横向位移超过 `TAB_DRAG_START_THRESHOLD`（4px）才算拖动 —— 阈值太小会吃掉普通点击；随后 `setPointerCapture` 抓住指针，`pointermove` / `pointerup` / `pointercancel` 挂在 `window` 上。

落点判定在 `src/tabDrag.js`（纯逻辑，plain node 可加载，组件与测试共用一份）。`planDropIndex` 回答「指针该插到哪」：先把被拖的那个自己从候选里剔掉，指针落在某个标签页的**左半边 → 插到它前面**，**右半边（含中线）→ 插到它后面**；下标统一是「去掉被拖的那个之后」的列表下标。中线归右半边，往右多动一点点就已经越过它。`reorderTabs` 负责搬动数组（先移除被拖的，再按目标下标插入），`sameTabOrder` 判「顺序没变就别动数组」。

视图层在 `TabBar.vue`：`draggingId` / `dropIndex` / `dropMarker` 三项进响应式（渲染要用），**DOM 元素和拖动态放普通变量** —— 塞进 `reactive()` 会让 `getBoundingClientRect()` 的 `this` 变成 Proxy，抛 Illegal invocation。指示线用 `box-shadow: inset` 而不是 `border`，不撑宽标签页，切换时文字不抖 1px。

落点在 `FilePanel.vue` 的 `reorderTab`：**重排不是导航** —— 活动标签页不变（不碰 `activeTabId`）、标签页对象是同一批（不复制）、数量不变；用 `tabs.value.splice(...)` 就地改数组而不是替换 `tabs.value`。持久化不用加代码：`saveState()` 按 `tabs.value` 顺序落盘，deep watcher → `scheduleSave()` 会在重排后自动写盘。

拖动结束后浏览器补的那个 `click` 是拖动余波，不能当「切换标签页」，否则松手会顺带跳到别的目录。用 `suppressClick` 标记吃掉它，在**下一次 `pointerdown`** 时作废（新一轮手势不被上一轮连累）。判据见 `scripts/tab-drag-check.mjs`（81 项：纯逻辑真值表 / 退化实现对照臂 / jsdom 端到端真拖 / 静态断言）+ `scripts/tab-drag-mutation.mjs`（14 个变异全部被抓到，含「中线归左」「永远插到最前」「复制标签页而非搬动」「拖完 click 不抑制」等）。

**锁定。** `Ctrl+Shift+L` 把当前目录记为锁定锚点（再按一次解除），`Ctrl+Y` 跳回锚点。锁定不阻止目录切换。本应用没有实现 TC 的 `Ctrl+Num*` 严格锁定。已锁定的标签显示锁标记。右键菜单：锁定当前位置 / 回到锁定位置 / 以当前目录重新锁定 / 关闭此标签页。锚点随标签页写到 `~/.minitc/tabs-<panelId>.json`。

**标签页的高亮只有当前页一条通道。** 「当前页」与「已锁定」是两个正交状态（2026-11-08 修：此前锁定页染了底色 `color-mix(in srgb, var(--tab-active) 70%, var(--accent) 12%)`，与当前页底色的 ΔE 只有 4.6~9.1，肉眼分不开；且 `.tab.locked` 写在 `.tab.active` 之后同优先级，「既当前又锁定」的标签页反被锁定规则盖掉底色）。现在：**当前页** = 强调色底（`--tab-active`，各主题按自己的 `--accent` 混 `--tab-bg` 30%）+ 2px 实线强调色底边 + 标题加粗 —— 全应用只有当前页带高亮。**锁定页不加任何样式**，只有 🔒 图标：染色会被读成「被选中」，加下边框又破坏标签栏的节奏（初版试过虚线底边，不协调，已撤）。锁定与当前正交，所以当前页照样显示锁图标。所有标签都预留同样宽的透明底边，切换当前页时文字不会抖 1px。判据见 `scripts/tab-style-check.mjs`（按四套主题实算 ΔE 与对比度，并断言锁定页底色与普通页**完全相同**）+ `scripts/tab-style-mutation.mjs`。

**跳回锁定位置会切到那个标签页。** 右键菜单里的动作落在**被右击的那个**标签页上，而一个面板一次只显示一个标签页 —— 所以跳一个后台标签页时，面板必须跟着切过去，否则目录变了而屏幕纹丝不动，用户看着就是「无效」（2026-11 修复）。判定在 `src/tabLock.js` 的 `planLockedJump`（纯逻辑，组件与测试共用一份）：它同时回答「跳不跳」和「面板要不要跟」。菜单里的「重新搜索」「跳到搜索根目录」同理。判据只认标签页 id 的身份，不认路径。

**历史。** 每个标签页独立目录历史栈，随标签页持久化，重启后仍能往回走，每档上限 100 条。新导航截断前进分支。后退 / 前进回到某个目录时选中刚离开的那个文件夹。已删除的目录或已拔掉的盘会从栈里剔除并继续找，剔除了几个会弹 toast。地址栏上的前进后退按钮无历史可走时置灰，不隐藏。鼠标 XButton1 / XButton2 走同一套历史栈，仅活动面板响应。

**书签**是全局一份列表（`src/bookmarks.js`，`~/.minitc/bookmarks.json`），和标签页锁定是两件事。搜索结果标签页是虚拟目录，隐藏星标，也不响应 `Ctrl+D`。星标用 `☆` / `★`，不用 `⭐`：emoji 由彩色字体渲染，`color` 对它无效。失效书签加删除线，点击时再验一次。 「最近访问」从该标签页自己的历史栈现算，最多 10 条，不含当前目录，不另存一份。两个面板各有一个下拉，共享一个「当前展开者」令牌。菜单的 mousedown / Esc 监听走 capture 阶段，Esc 还会 `stopPropagation`，以免连带关闭预览。

**搜索结果标签页没有历史。** `minitc://search/{id}` 不是真实目录。从结果集跳进真实目录时重新起一段历史。

**窗口切回。** 从外部程序切回时重新列目录、恢复选中并滚动到可见、把键盘焦点交还文件列表。正在输入或焦点在预览区内时不抢焦点。这是与「启动焦点」互相独立的一条路径：前者靠 `tauri://focus` / window focus 事件，后者靠 splash 移除信号；两条都收敛到同一个 `focusList()`，守卫条件一致。

**目录大小缓存**按标签页分桶。`setPath()` 是所有目录切换的唯一收口（面包屑、返回上级、前进后退、书签、锁定跳转、搜索结果下钻），在这里丢弃缓存。重新列当前目录不经过 `setPath`，所以切窗回来数字还在。一旦切换目录就清空，即使切回来也不恢复。大目录统计期间若用户已经导航走，晚到的结果丢弃。删掉文件夹时同步清掉它的大小条目。计算中的 `...` 占位曾经因为判断顺序永远走不到，会显示成 `NaN undefined`。

## 复制、移动、拖拽与压缩

**右键解压。** 压缩包（zip/rar/7z/tar/gz/iso…）自动探测本机的 7-Zip / WinRAR / unzip。多选时按顺序逐个解压，图形界面工具会等上一个窗口结束再启动下一个。

`extract_archive` / `add_to_archive` 只接受 `tool_id`（`get_archive_tools` 探测时下发的标识）。可执行文件路径与参数模板由后端从自己的发现结果里查。未知 id 直接报错（`未知的压缩工具 id`），注册表为空时才补跑一次探测。曾经把前端传来的 `tool_exe` 直接交给 `Command::new`，webview 里任何 XSS 都能把它换成 `cmd.exe`。

**以管理员身份运行**（Windows，弹 UAC）由后端按内容判定。`.exe` / `.com` / `.scr` 要读出 `MZ` + `PE\0\0` 头。`.bat` / `.cmd` / `.ps1` 要真有可执行命令行。`.lnk` / `.msi` / `.msp` 按扩展名放行。不查注册表的文件关联。启动方式：`.bat/.cmd` → `cmd /c`，`.ps1` → PowerShell，`.msi/.msp` → `msiexec /i|/p`，其余直接启动。工作目录设为文件所在目录。只作用于右键点的那一行。已标记剪切的行该菜单置灰。拒绝 UAC 只提示「已取消管理员权限请求」。

**复制 / 剪切 / 粘贴**走 Windows `CF_HDROP`，可与资源管理器互拷。同名文件夹冲突时合并，例如把 `root/a/a` 移动到 `root/`，内容并入已存在的 `root/a`。仍拒绝把目录移动到自身内部（`root/a` → `root/a/b`）。

「是否合并目录」与「是否覆盖文件」是两个独立决策。移动到已存在的同名目录必须合并（`rename` 到非空目录不可能，整体替换会丢数据），但合并进去的每一层遇到同名文件时，仍然尊重冲突框里的跳过 / 覆盖。早先共用一个 `overwrite` 参数，为了目录合并只能传 `true`，那个 `true` 会漏到每个叶子冲突上。

只有「整棵树完整无冲突地搬走」的源才会被删除。判据是 `copy_all` 回报的 `moved_sources` 白名单。用户选择「不覆盖」产生的是静默跳过，用「错误列表为空」当判据会把从未写到目标的文件删掉。

**不跟随符号链接与目录联接。** `Path::is_dir()` 会跟随链接、对联接返回 `true`，指向自身祖先的联接会让遍历无限嵌套（实测 `loop\loop\loop\…`）。Windows 只在路径超过 `MAX_PATH`（约 260 字符、约第 31 层）时兜底，于是复制出约 30 层幽灵目录并报告成功。复制成普通目录会在链接位置留下空目录。重建链接要手工拼 `FSCTL_SET_REPARSE_POINT`，写错只会得到无从诊断的 `ERROR_ACCESS_DENIED`。另有 64 层深度上限，触顶明确报错：静默截断在移动时会把源侧未复制的尾巴删掉。

**F5 / Shift+F5** 把当前活动面板的选中项送到对面面板当前目录，完全不碰剪贴板。执行后两个面板都刷新，焦点留在源面板。已经直接躺在目标目录里的项会跳过。两栏停在同一目录时提示「对面栏与当前栏在同一目录」。焦点在内联改名输入框内时 F5 不生效。

**拖拽**依赖 `tauri-plugin-drag`（CrabNebula 的 drag-rs）。前端在文件行 `dragstart` 时调用 `startDrag({ item: 绝对路径, mode: 'move' })`。Rust 后端走 Windows OLE `DoDragDrop` / macOS `NSPasteboard`，写出 `CF_HDROP` / `NSFilenamesPboardType`。预览图标故意传一个无法解码的字节（0x00），让 drag-rs 跳过 `IDragSourceHelper::InitializeFromBitmap`，由 OS 从 `CF_HDROP` 渲染文件图标。传了真实图标会覆盖 OS 默认渲染。Linux 下 drag-rs 需 GTK 应用窗口，跨进程拖出不保证。`dragDropEnabled: true` 让 Tauri 接管 webview 拖放，配合 `tauri://drag-enter / drag-over / drag-drop / drag-leave`。前端 `elementFromPoint(x, y)` 反推落点。自拖自走 move，外部拖入走 copy。

**覆盖写文件的三条规矩**（复制/移动曾经在三处先删目标再写，而那一步发生在一个字节都还没拷之前）：

- 普通文件目标不预先删除，由 `copy_file_with_progress` 用「同目录 tmp + `rename`」原子替换。tmp 必须建在目标的同级目录，放 `%TEMP%` 会跨卷，最后一步退化成非原子的 copy+delete。`fs::rename` 覆盖已存在文件在 Windows 上是原子的（`MoveFileExW` + `MOVEFILE_REPLACE_EXISTING`）。
- 只有目标是非空目录时才需要预删。`rename` 换不了非空目录（`ERROR_DIR_NOT_EMPTY`），`create_dir_all` 也覆盖不了文件。空目录不用。
- 移动时若必须清空目标，先把源 park 成临时名，目标空出来后再改名回去。任何一步失败都把源改名回原位。提交失败时如实报出文件仍在哪个临时名下，绝不删除。

Windows 上 `fs::rename` 会无条件覆盖已存在目标（连目录 rename 到已存在文件也成功），所以不能靠 rename 报错来避让占用名。`park_source` 先用 `symlink_metadata` 查存在性。

纯逻辑要能单测，就把 IO 以参数注入。例如 `copy_all` 把「某个任务怎么处理、是否污染其所属源」抽成 `plan_task_action(...)`。

## 搜索

`Alt+F7` 与 `Ctrl+F` 同效。文件名语法：分号分隔多个模式，`*` / `?` 通配符，不含通配符的普通词按「名字包含」匹配，留空列出全部。另有「区分大小写」「包含隐藏文件」。内容搜索自动跳过二进制（前 4KB 含 NUL）和大于 8MB 的文件。

后端 `start_search` 在独立线程里跑。结果以 `search-batch` 事件分批回传（每 200 条或 200ms 一批）。扫描期间 `search-progress`（约每 300ms）回传已扫描条目数和当前目录。结束发 `search-done`。`cancel_search` 置标志位，线程在每个条目上检查。新搜索自动取消上一次，每批结果带 `id` 校验。

结果列表虚拟滚动，默认上限 5000 条。

遍历只用 `DirEntry::metadata()`（Windows 上复用目录扫描已返回的 `WIN32_FIND_DATA`，零额外系统调用），不用 `fs::metadata(path)`。实测 4782 个条目：373 ms vs 1.3 ms；`C:\Program Files` 递归 51100 个条目：1.89 s vs 0.22 s。目录内排序用 `sort_by_cached_key`。

**模态。** 搜索框打开期间 Esc 在 capture 阶段关闭它，其余按键不穿透。关闭时焦点归还打开前的那个元素。

**诊断日志**写到 `%USERPROFILE%\.minitc\logs\search.log`（每次搜索覆盖）。记录入口参数、进入的每个目录、每个命中、三种事件的 `emit` 结果（`emit` 失败以前被 `let _ =` 吞掉）、`read_dir` 失败，以及汇总行。搜索线程包在 `catch_unwind` 里，panic 也会发 `search-done`，panic 信息通过全局 hook 写进同一文件。

**送到面板。** 结果在目标栏开一个新标签页，面板接管事件流继续接收后续批次。地址栏显示「搜索中…」时，关掉对话框不会取消扫描。只有刷新会重新跑一遍。

这类标签页的路径是哨兵 `minitc://search/{id}`。每个文件条目自带绝对路径。后端 `FileEntry` 有 `path` 字段，前端取绝对路径统一走 `src/paths.js` 的 `entryPath()`。哨兵长得像 URI scheme，不会与盘符或 UNC 冲突。同名是常态，删除后移除行、剪切灰显、目录大小缓存一律按绝对路径匹配。

排序默认「按搜索顺序」（后端 DFS 流出的原始顺序）。该排序返回同一份数组引用。流式追加时若重新排序或拷贝，行会在光标下跳动。

做不到的操作会明确拒绝：粘贴、拖到列表空白处、新建目录、锁定标签页、返回上级。解压可用，但每个压缩包解到它自己的父目录。结果集标签页不持久化。

## 重复文件

判重靠内容。先按文件长度分组（零 IO），同长度组内先比首尾各 64 KB，再逐字节流式比全文件。不用哈希：哈希碰撞在这里意味着静默删掉用户还想要的文件。`Cargo.toml` 里没有哈希依赖。

比较结果分三态：相同 / 不同 / 读不出来。读不出来的永远不会被当成重复。0 字节文件默认不参与（前端固定传 `includeEmpty: false`）。不跟随符号链接，目录链接不下钻，深度上限 64 层。

每组默认保留修改时间最新的一份（mtime 相同则按路径取小者）。单选圆点换保留项，复选框单独取消某个副本。取消保留项的复选框无效。「本组全选」只作用于本组。

**删除前重新核对**（`dedup_delete`）。每个文件进回收站之前重新 `stat`，长度或修改时间对不上就跳过，报进「已变化」。判「存在」用 `symlink_metadata`，`metadata` 会跟随链接。

整批用一对 `begin_trash_delete` / `commit_trash_delete` 包住，可以一次 `Ctrl+Z` 全撤回。撤销栈深 1，不能每个文件开一次括号。不提供永久删除。

Windows 上把文件送进回收站是一次跨卷移动。后端每删一个文件后发 `dedup-delete-progress`。进度条按「已删除」前进，跳过和失败的项不算进分子，否则一次全是失败的删除会走到 100%。不能由前端分批调用 `dedup_delete` 来做进度，那会把回收站括号开成 N 次。节流是每 1 个文件或 60ms，最后一步强制上报。删除进行中对比列表整体隐藏，Esc 和点遮罩不关闭对话框。

删除完成后清空对比列表，`hasRun` 回到 false，结果摘要留在状态区。成功消息走 `notice`，有失败时同时写进 `error`。扫描按钮只在扫描中或删除中禁用。`DEDUP_CANCEL` 是 `HashMap<u64, Arc<AtomicBool>>`，和 `SEARCH_CANCEL` 那个单槽相互独立。模态行为与搜索框一致。删除完成后刷新两个面板。

前端判定在 `src/dedupRules.js`。测试见 `scripts/dedup-rules-check.mjs` 与 `scripts/dedup-rules-mutation.mjs`，后端比较逻辑在 `src-tauri/src/dedup.rs`。

## 删除与撤销

`Delete`（`Ctrl/Cmd+Backspace` 同效）移入回收站。`Shift+Delete` 永久删除，不弹确认框。权限不足时两者都回退到 UAC 提权删除。删除后光标落到最后删除项的下一个文件；若删的是末尾一段，则回退到前面最近的幸存项。

删链接走 `remove_link_or_tree`：联接用 `RemoveDirectory`，其余用 `DeleteFile`。断链也能删掉。移动/复制路径上的删除也走这个入口。

`Ctrl+Z` 只恢复最近一次送入回收站的项目，多选算一步。彻底删除和 UAC 提权删除都不可撤销。改名、移动、覆盖也不在这个栈里。只认 mini-tc 自己送进回收站的那一步。输入框里的 `Ctrl+Z` 仍是文本撤销。

原位置被占用时不覆盖，可选改名恢复（`report.txt` → `report (1).txt`，复用批量重命名的 Windows 合法名校验）或跳过。

**怎么知道删了哪些回收站条目。** `trash::delete` 只给一个 `Result`。`trash` crate 自带 `os_limited::list()` / `restore_all()`（仅 Windows / Linux，macOS 无此模块，该平台不可撤销），不必自己解析 `$RECYCLE.BIN`。删除整批的前后各取一次回收站条目 id 做差集（`begin_trash_delete` / `commit_trash_delete`）。快照按批取。差集还要和本次实际删除的路径集合求交集，避免把删除期间别的程序塞进去的条目认进来。同一路径删过两次时按 `time_deleted` 取最新的一条，`list()` 不保证顺序。

## 批量重命名

规则：查找替换（可选正则、区分大小写）、序号（起始值 / 步长 / 位数；自动追加成 `名称_1`，或用 `[N]` 占位符）、前后缀、大小写（小写 / 大写 / Title Case / camelCase / kebab-case / snake_case）、扩展名（保留 / 转小写 / 替换 / 去掉）。查找替换、大小写、序号只作用于主名。

冲突与非法名在动手之前标红：非法字符、以点或空格结尾、Windows 保留设备名、超过 255 字符、与本批次其他项重名、与目录里已存在的项重名。有一项有误，「重命名」按钮禁用。判重按目录分组且忽略大小写。本批次里被别人腾出来的名字（`a→b` 且 `b→a`）不算冲突。

环形改名走两阶段：先落到临时名再改到目标名。任一步失败就逆序回滚已完成的改动。回滚本身也失败时，列出残留路径。

**序号输入框被清空时回落到默认值，而不是变成 0。** 对话框用 `v-model.number` 绑在 `<input type="number">` 上，清空得到的是空串（Vue 的 `looseToNumber("")` 是 `parseFloat("") || ""`）。守卫 `Number.isFinite(+v) ? +v : 1` 对此失明，因为 `+""` 就是 `0`。清空「起始」会从 0 编号；清空「步长」会让每一行拿到同一个序号，而 `a_1/b_1/c_1` 互不相同，判重不会触发，整批会顺利执行并把名字改错。`seqNumber(value, fallback)` 只把空（`null` / `undefined` / 空串 / 纯空白）当缺失，`0` 是合法起始值。解析用 `Number`，免得 `"3abc"` 被 `parseInt` 当成 `3`。

后端复用 `rename_file`。规则与执行顺序是纯函数（`src/renameRules.js` / `src/renameRunner.js`）。执行期间规则区是 `<fieldset disabled>`。回传给面板的新旧名对照取自执行时的计划快照。回滚过的批次不回传对照。搜索结果标签页里改完名就地更新那一行。

## 文件属性与视频元数据

「文件属性」窗口（`Ctrl+Enter` / `Alt+Enter` / 右键「属性…」）的元数据在后端一次读完，前端只负责摆出来。后端命令 `read_file_properties` 返回 `FileProperties`，除文件系统信息外还有两块可选元数据：`image`（`Option<ImageMeta>`）与 `video`（`Option<VideoMeta>`）。

**图像**（`src-tauri/src/imagemeta.rs`）按文件头判定格式，逐个解 JPEG / PNG / WebP / GIF / BMP / TIFF / HEIC / AVIF，读出尺寸、色彩类型、位深、方向，以及 EXIF（含 GPS）。

ISO BMFF 这一支只认**图像 brand**（`imagemeta::IMAGE_BRANDS`：heic / heix / hevc / hevx / mif1 / msf1 / avif / avis / crx / jxl）。MP4 / MOV / M4V / 3GP 的文件头与 HEIC 完全一样，只有 brand 能分开；把它们认成图像，属性窗口就会给一个视频同时显示「图像信息（格式 HEIF）」和「视频信息」。这份清单与 `videometa` 排除图像时用的是**同一份**（`use crate::imagemeta::IMAGE_BRANDS`），两边互为补集 —— 各写一份必然漂。

**视频**（`src-tauri/src/videometa.rs`）是同一套思路：不引第三方 crate，按文件头分流到四套解析器 —— ISO BMFF（MP4 / MOV / M4V / 3GP）、Matroska / WebM（EBML）、AVI（RIFF）、FLV（AMF0）。读出容器格式、时长、分辨率、帧率、视频 / 音频编码、声道、采样率、平均码率、创建时间，外加容器自带的标签（iTunes `©xxx`、QuickTime `com.apple.quicktime.*`、`meta/keys` 自定义键）与内嵌的完整 EXIF / XMP。

四个判定是这套东西的骨架：

- **按文件头，不按扩展名。** 扩展名可以随便改，文件头不会骗人。
- **必须真的有视频轨才认领。** `.m4a` 也是 ISO BMFF，纯音频文件不认 —— 否则属性窗口会给一个音乐文件显示「视频信息」。HEIC / AVIF 走的是同一套 box 结构，但它们是**图像**，brand 命中就直接返回 `None`。
- **图像与视频互斥。** 一个文件要么被认成图像，要么被认成视频，要么都不是 —— 不能既显示「图像信息」又显示「视频信息」。ISO BMFF 里能同时满足两边的只有 brand 清单，所以两边共用一份（`imagemeta::IMAGE_BRANDS`）。前端再补一道闸：`FilePropertiesDialog.vue` 的 `image` computed 在 `video` 存在时直接返回 `null`。
- **解析失败只少几行，不报错。** 所有字段都是 `Option`，读不出来就是 `None`，窗口里那一行不显示。属性窗口对任何文件都要能打开。

显示尺寸取 `tkhd` 而不是 `stsd`：竖屏视频的 `tkhd` 已经按旋转矩阵交换过宽高，和资源管理器显示的一致；`stsd` 给的是编码尺寸，只作兜底。

平均码率是「文件大小 ÷ 时长」，即整个文件的平均码率（含容器开销与音视频轨之和）—— 容器里通常没有可靠的轨道级码率。

**前端。** `FilePropertiesDialog.vue` 按「基本信息 / 图像信息 / 视频信息 / GPS / EXIF / 视频标签」六个区块渲染。GPS 同时服务图片与视频（`image.gps || video.gps`）：照片的 GPS 来自 EXIF，手机录的视频的 GPS 来自容器的 ISO 6709 位置串或 XMP。「图像信息」区块在文件被认成视频时不渲染 —— 后端已经不认视频为图像，前端这道闸是兜底（MP4 / MOV 的文件头与 HEIC 同源，两边都探到过同一个文件，属性窗口里那个「格式 HEIF」的图像区块只是噪音）。

**格式化的唯一实现。** 时长与码率的格式化原本是 `VideoPreview.vue` 里的本地 `fmtTime`。属性窗口也要显示时长，再抄一份就会出现「同一个视频，预览里 01:30、属性里 1:30」这种漂移 —— 与当初 `formatBytes` 有 8 份副本是同一类问题。所以把语义原样搬进 `src/format.js`（`formatDuration` / `formatBitrate`），两个调用点都从那里取。码率按十进制换算（1 kbps = 1000 bps），与容器自己的口径一致。

测试见 `scripts/file-properties-check.mjs`（跨文件接缝 + 21 个变异臂）与 `scripts/format-duration-check.mjs`（纯函数表 + 对照臂 + 8 个变异臂）。

## 字幕自动生成

把视频里的语音识别成中文字幕，产出 `.srt` 写到视频同目录。代码在 `src-tauri/src/asr/`，前端在 `src/asrGate.js` + `src/components/PluginSettingsDialog.vue` + `VideoPreview.vue`。

**产出物落在视频同目录、且与视频同名**，于是现有的字幕探测（`subtitleGate.js` 的 `subtitleCandidates`）零改动就能捡到它 —— 前端的字幕渲染部分一行没动。这是整个功能能做得这么省的关键。

### 引擎选型：SenseVoice，不是 Whisper

中文场景下 Whisper 系明显吃亏。同一批 184 段中文测试集、同机 CPU 微平均字错率（CER）：

| 方案 | 中文 CER | 体积 | CPU 速度 |
|------|---------|------|---------|
| **SenseVoice int8** | **8.0%** | 228 MB | ~27× 实时 |
| Paraformer | 9.9% | 237 MB | ~27× 实时 |
| whisper.cpp small | 22.1% | 244 MB | 较慢 |
| whisper.cpp large-v3-turbo | 23.2% | 809 MB+ | 更慢 |

选 **sherpa-onnx crate 2.0.4**（Apache-2.0）而不是 whisper-rs：whisper-rs 要编译 C++（cmake + bindgen），本机与 CI 都没装 cmake；sherpa-onnx 默认**静态链接**并由 build.rs 自动下载预编译归档，CI 零额外工具链配置。sherpa-onnx 官方还自带 `generate-subtitles.py`，「VAD 切段 → 逐段识别 → 出 SRT」是官方盖章的流程。

### 实测数据（本机跑通，非估算）

| 指标 | 值 |
|------|-----|
| 静态链接后二进制体积 | 19.0 MB（含 onnxruntime，模型不含） |
| 识别速度 | RTF 0.037，约 27× 实时（5.59s 音频耗时 0.21s） |
| 模型加载 | 0.95s |
| 228 MB 模型下载 | ModelScope 实测 9.8s（24 MB/s） |
| 模型 SHA-256 | 与上游官方公布值逐字节一致 |
| 实际输出 | `开饭时间早上9点至下午5点。` + token 级时间戳 |

### 平台：只做 Windows

依赖下沉到 `[target.'cfg(windows)'.dependencies]`：

```toml
[target.'cfg(windows)'.dependencies]
sherpa-onnx = "2.0.4"
symphonia = { version = "0.5", features = ["isomp4", "aac", "mkv", "mp3", "pcm", "wav"] }
rubato = "0.16"
```

**这一点实测验证过**：`cargo metadata --filter-platform x86_64-apple-darwin` 显示 macOS 的依赖树里不含 `sherpa-onnx` / `sherpa-onnx-sys` / `symphonia`。因此 macOS / Linux 构建**不会**触发 sherpa-onnx-sys 的 build.rs（不下载那 130 MB 归档），onnxruntime 也不进二进制 —— 那两个平台的体积与现在完全一致，现有功能不受影响。

macOS 排除的**四条硬伤**（不是「可能有风险」）：

1. release 构建链接失败 —— Rust 传 `-nodefaultlibs`，clang 的 `libclang_rt.osx.a` 不会自动加入；onnxruntime 的 CoreML 代码有 `@available` 检查，降级成对 `___isPlatformVersionAtLeast` 的调用。std 自 1.91 起有该符号的弱定义，但 release 的 LTO 会丢掉它 → **dev 能过、release 报 undefined symbol**。多个 ORT + Rust 项目（docling-onnx、ort-sys、aidaemon）都踩过。
2. sherpa-onnx-sys 自己不补这些链接项 —— 它的 build.rs 在 macOS 上只加 `c++` 与 `Foundation`，不加 CoreML 框架、不加 `clang_rt.osx`。
3. 运行时 libc++ 符号缺失 —— 静态链接把 onnxruntime 的 C++ 编进可执行文件，`std::to_chars(double)` 需 macOS 13.3+，旧系统启动即崩。
4. 官方预编译归档不含 CoreML EP，arm64 slice 继承 universal2 构建，实测比 arm64-only 慢约 3 倍。

代码结构上已为将来预留：`asr/mod.rs` 用 `#[cfg(windows)]` / `#[cfg(not(windows))]` 分成 `real.rs` 与 `platform` stub 两支，非 Windows 平台的命令照常注册但返回「当前平台暂不支持」；前端用 `asr_supported()` 决定是否显示入口。

### 模型下载

模型**不进安装包**，运行时下载到 `~/.minitc/models/`：

```
~/.minitc/models/sense-voice/{model.int8.onnx,tokens.txt}
~/.minitc/models/vad/silero_vad.onnx
```

每个文件配多个候选源，逐个尝试，SHA-256 校验通过才落到最终路径（不通过就删临时文件换下一个源）。已就绪则跳过 —— 重复点「下载」不会重下。

**源的选择有坑**：

- SenseVoice 用 ModelScope 仓库 `pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue`。**不要用 `iic/SenseVoiceSmall`** —— 那是 PyTorch 格式（`model.pt` 936 MB），onnxruntime 读不了。
- VAD 用 `xnnehang/k2-fsa-silero-vad`（643,854 字节）。**不要用社区的 `silero-vad-onnx`** —— 那是 v4/v5，文件大小不同（2.3 MB），与 sherpa-onnx 的接口不匹配。

### 四个必须知道的实现约束

1. **VAD 必须按 512 样本分块喂入。** 整块喂会漏掉绝大部分语音 —— 实测整块喂 5.59s 只切出最后 0.34s，改分块后正确切出完整语音。症状有迷惑性：识别本身完全正常，只有分段结果不对，容易误判成 VAD 模型坏了。根因是 VAD 内部按窗口推进状态机，一次灌入整块时只有末尾那一帧被正确处理。
2. **symphonia 必须开 `isomp4` + `aac` feature。** 默认 feature 只含 wav/mkv/ogg/mp3，**不含** mp4 与 AAC —— 而 mp4 是最常见的视频容器、其音轨几乎都是 AAC，不开则 mp4 直接探测失败。
3. **mp4 + AAC 的声道数要从解码后的 `spec.channels.count()` 取**，不能用 `params.channels`。symphonia 0.5 的 `esds.fill_codec_params()` 只填 `codec` 与 `extra_data`，**不填 channels** —— 这是上游限制，不是用法问题。若按 1 声道兜底，立体声 AAC 会被当成单声道处理，交错数据错位，解出来全是噪声。
4. **畸形文件会让解码器死循环，必须有守卫。** 一个 stsz 语义写错的 mp4 让 symphonia 的解复用器陷入 `next_packet()` 不断返回 `DecodeError` 的死循环：识别线程永远占着引擎锁，用户连「取消」都做不到，实测挂死 15 分钟。修复是两道闸 —— 连续解码失败超 1000 次就放弃；解码出的采样数超「文件大小 × 16」就中止。同一个畸形文件修复后 1 秒内返回明确错误。**用户手里有截断的下载、损坏的相机文件是很常见的**，这不是假想场景。

### 其它坑

- **模型已就绪时打开开关，界面会卡在「下载中 0%」**（已修）。前端 `startDownload()` 无条件把 `downloading` 设为 `true` 再调后端；而后端在「已就绪」时是**秒回**（同步发 `download-done`、不 spawn 下载任务），不会发进度事件 —— 于是没人收掉那个「下载中」标记，界面永远停在 0%。修法是**调后端之前自己先问一次状态**，已就绪就不下载。判定抽到 `src/asrModelState.js` 的 `shouldStartDownload()`，前端与判据脚本共用一份实现。
  - 注意判定必须是 `installed !== true` 而不是 `!installed` —— 后者在「状态还没查出来」（undefined）时会误判成「已就绪」而跳过下载，用户点了开关却什么都没发生。
- **「状态未知」不能显示成「未下载」**（已修，这是用户实际遇到的「每次打开插件设置都要我下载」）。前端把 `installed` 的初值当成了「没下载」，而状态查询要读 239 MB 的模型文件（算 SHA-256），这段时间里面板显示的是「模型尚未下载…立即下载」，用户一看就点下载 —— 于是真的开始下载。修法是加 `statusLoaded`：查完之前显示「正在检查模型状态…」，只有确认没下载才显示「立即下载」。
  - 配套的后端改动同样重要：**状态查询不该每次重算哈希**。算一次 239 MB 的 SHA-256 在 debug 构建下要 **3.3 秒**（release 约 0.13 秒），而状态查询会被频繁调用（打开面板、每次预览视频、每次切开关）。修法是缓存校验记录到 `~/.minitc/models/verified.txt`（含大小 + 修改时间 + 哈希），大小与修改时间都没变就复用结论。实测：**3.3 秒 → 0.2 毫秒**。
  - 记录以「大小 + 修改时间」为键是构建系统的标准做法，但有个前提：**拿不到修改时间时一律不信任记录**（否则文件被换成同样大小的另一个文件会漏过去）。所以 `Verified::matches` 里 `mtime.is_some()` 是硬条件。
  - **`asr_supported()` 不该查模型状态** —— 它问的是「这个平台支持吗」，跟模型在不在磁盘上无关。原先它顺手调了 `model_status()`，于是这个最轻量的调用也顺带哈希了 239 MB。
  - **`model_status()` 不能阻塞在引擎锁上**。识别全程持有 `ENGINE` 锁（一次 1 小时视频的识别可能持续几分钟），而状态查询会去抢那把锁 —— 识别进行中打开插件面板会把界面拖死。改用原子量 `ENGINE_LOADED` 记录「引擎是否已加载」，`reset_engine` 改用 `try_lock`（抢不到说明识别正在跑，那时引擎正被使用，丢不了）。
- **模型目录必须与其它配置用同一个主目录解析**。`asr::models_root()` 原先自己读环境变量、且**优先 `HOME`**，而项目其它地方（`home_dir()`）在 Windows 上优先 `USERPROFILE`。两者不一致时模型会落到与配置文件不同的目录 —— 于是「明明下载好了，界面却说没下载」。现在统一走 `crate::home_dir()`。
- **symphonia 0.5 与 0.6+ 的 API 差异不小**，按 0.6+ 的记忆写会编译不过。0.5 里 `CodecParameters` 是结构体（不是枚举）、没有 `TrackType`、解码器走 `make()`（不是 `make_audio_decoder()`）、`SampleBuffer` 在 `core::audio` 且 `new()` 收帧数、`Packet.track_id` 是私有字段要用方法取。
- **rubato 0.16** 的 `FftFixedIn::new` 收 **5 个参数**（多一个子块数）；`process()` 要求**每个声道都喂满块大小**，静音声道也要给等长的零数组，否则报 `Insufficient buffer size`。
- **链接器裁剪会让体积测量失真。** 只引用纯 Rust 结构体时，onnxruntime 的符号被全部裁掉，测出 130 KB；必须真正调用到 `OfflineRecognizer::create()` 才测得准值 19 MB。
- **sherpa-onnx-sys 的 build.rs 用 ureq 下载归档，不走系统代理配置。** CI 直连 GitHub 没问题，但国内开发者本地构建会失败（`Proxy failed to connect`）。可用 `SHERPA_ONNX_ARCHIVE_DIR` 指向本地存放的归档目录（文件名须与自动下载时一致）。归档 Windows 侧 130 MB。
- **进度回调一开始用「已完成的语音段数」，前端算不出百分比**（不知道总共多少段）。改成「已处理的音频位置（秒）」+「音频总时长」，前端直接相除。

### 判据

`scripts/asr-gate-check.mjs`（55 项：纯逻辑 + 对照臂 + 静态断言）与 `scripts/asr-gate-mutation.mjs`（13 个变异全部被捕获）验证并发守卫与接线。守卫与 `subtitleGate.js` 同构 —— 用对象身份而非序号，理由见那份文件的注释。

**「正在识别字幕」一直停在 0% 的病根与修法**：`recognize()` 原先只在 VAD 切出语音段并解码完成后才回调 progress，音轨提取（`audio::extract` 解码整条音轨 + rubato 重采样）、首次加载 ~239 MB ONNX 模型、扫描开头静音这几段长耗时里一条事件都不发；前端又用 `toFixed(0)` 显示，一小时视频前几十秒即使有进度也取整成 0%。现在回调带 `stage`（`extract` / `model` / `recognize`），VAD 喂入循环每约 1 秒音频上报一次扫描位置、`processed` 取单调 max 防止进度条倒退；前端按阶段显示文字、10% 以下保留一位小数，0% 时用流动亮带表示进行中。判据：`scripts/asr-progress-check.mjs`（45 项）与 `scripts/asr-progress-mutation.mjs`（8 个变异全部捕获）。

**换片后进度条串到上一个视频的病根与修法**：`asr://recognition-progress` 是全局事件，切走后旧视频的识别仍在后台跑并落盘 `.srt`（见 `asrGate.js` 的「写文件不受 gate 约束」），旧监听器不判断归属，且 `loadVideo()` 没清 `asrProgress`/`asrStage`，于是旧视频的阶段和百分比直接铺到新画面。现在后端 `RecognitionProgress` 带完整 `path`；前端 `src/asrProgress.js` 的 `asrProgressBelongs()` 按完整路径（兼容旧 filename payload）与 `asrRunningFor` 双重归属过滤，`loadVideo()` 只清展示态而保留 `asrRunningFor`（后端单任务占用事实）；`asrBusy` 改由 `asrRunningFor` 派生、进度条条件改绑 `asrProgress >= 0`，避免旧任务占用时显示空进度条或弹「已有识别任务在进行中」。后端忙时新视频的自动识别记为 `pendingAsr`，旧任务成功/失败收尾后由 `runPendingAsr()` 经 `asrGate.lands` 复核再补跑。判据：`scripts/asr-progress-ownership-check.mjs`（26 项）与 `scripts/asr-progress-ownership-mutation.mjs`（10 个变异全部捕获）。

`scripts/asr-model-state-check.mjs`（25 项）与 `scripts/asr-model-state-mutation.mjs`（8 个变异全部被捕获，1 个等价变异已标注）验证「模型已就绪时不下载」。

`scripts/asr-status-pending-check.mjs`（24 项）与 `scripts/asr-status-pending-mutation.mjs`（8 个变异全部被捕获）验证「状态未知不得显示成未下载」这一组行为 —— 前端的 `statusLoaded` 守卫、后端的校验缓存、`asr_supported` 不碰模型文件、模型目录与配置同源。

后端另有 `cargo test --lib`（120 项，含畸形文件防挂死与校验记录缓存）。

### 诊断工具

- `cargo run --release --example asr_probe -- <文件>` —— 端到端跑完整链路，绕开前端定位问题。
- `cargo run --release --example probe_audio -- <文件>` —— 只看音轨能否解出（轨道信息 + 时长 + rms/peak），区分「容器读不了」与「音频里没人说话」。

## 配置落盘与窗口几何

**窗口几何**存在 `~/.minitc/window-state.json`（dev 模式为 `window-state-dev.json`），由 `src-tauri/src/window_state.rs` 在 `setup` 阶段读写，前端不参与。`tauri.conf.json` 里窗口 `visible: false`，几何套用完才 `show()`。最大化 / 全屏 / 最小化时读到的几何不可信（全屏等于整块屏幕，最小化时 Windows 给 `-32000`），这些状态下只更新标志位。外接显示器拔掉后，若整条标题栏不在工作区内，回退到居中。`ScaleFactorChanged` 一并采样。`Moved` / `Resized` 只保留最后一次几何，后台线程每 400ms 落盘，关闭时再强制同步一次。

**全部配置**经由 `load_config` / `save_config` 落到 `~/.minitc/<name>.json`。这条通道坏掉时，文件解析失败，各 store 的 `catch` 静默回落默认值，书签、标签页、键位会一起消失。

- **完整性**在后端 `src-tauri/src/atomic_file.rs` 的 `write_atomic()`：先写目标同目录下的临时文件（`create_new` 独占占名）、`sync_all`、再 rename 覆盖。写入失败时目标原封不动。`save_config` 与窗口几何存档共用它。原先 `window_state.rs` 的注释声称「Windows 上 rename 不能覆盖已存在的目标，必须先删」——前半句经实测是错的（`MoveFileExW` + `MOVEFILE_REPLACE_EXISTING`），先删等于凭空开了一个「文件不存在」的窗口。
- **顺序**在前端 `src/configWriter.js`。`api.js` 用它包住 `invoke("save_config")`，按 name 建 promise 链。同一个配置名的多次写入按调用顺序落地。不同 name 之间仍然并行。不要在后端用 Mutex 统一：原子写保证不了顺序，Mutex 的获取顺序也不是 FIFO，跨阻塞文件 IO 持锁是本项目吃过亏的反模式。链尾的 `.then(noop, noop)` 让存进 map 的 promise 永不 reject，否则一次写失败会让该配置名后续每一笔都跟着失败。

标签页状态的两个 `watch` 走 200ms 防抖。防抖只是省掉重复写。

**分栏比例**存在 `~/.minitc/panel-split.json`，存的是左栏 flex-grow 系数。两侧 wrapper 都是 `flex-basis: 0`。落盘 300ms 防抖，拖动路径本身也参与调度，这样鼠标在窗口外松开、收不到 `mouseup` 时，最后一次移动仍会写盘。恢复时 clamp 到 20%–80%，非有限值退回 50/50。配置读取是异步的，若用户在这期间拖了分隔条，以用户操作为准。

## 开发环境

Windows 请装 **2022 Build Tools**（Community / Professional / Enterprise / BuildTools 均可），装在默认路径 `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools`。`dev.sh` 的 MSVC 探测扫这几个路径，装在别处会漏检并静默退回 rustup 默认工具链，导致找不到 `link.exe`。

若 `cargo check` 报 `rmeta encoder panic` 或 `拒绝访问 (os error 5)`，多半是安全软件 / 零信任客户端的文件操作拦截（如腾讯 iOA 的 `fileflow` minifilter），它会劫持 rustc 写增量编译目录的写入，导致增量缓存残缺，也会把构建产物搬进回收站。根因信号是输出里的 `error copying object file ... to incremental directory`。关掉对应软件的文件管控模块。验证时要做真实的源码内容改动，`touch` 不会触发这个 panic。

**启动脚本只有 `dev.sh`**（Windows 上在 Git Bash 里跑），外加 `scripts/cargo-check.sh`。此前并存 `dev.bat`、`scripts/check.bat`、`scripts/check.ps1`，四份探测逻辑互相漂移，后三个已删除。`cargo-check.sh` 按 `sort -V` 取最大的 MSVC/SDK 版本，按脚本位置定位项目根。它曾经写死 node 目录 `22.22.2`，实际目录名是 `22.22.2-6`。

`npm install` 只在 `package.json` / `package-lock.json` 变化后才会真正执行。强制安装用 `./dev.sh deps`。

**Node 版本**由 [`scripts/pick-node.js`](scripts/pick-node.js) 决定：按 `engines.node` 过滤后取最新的一个（PATH 从前往后，然后各版本管理器目录），选中目录写到 stdout，诊断走 stderr。

此前两个启动器按字典序取第一个命中，`22.12.0` 永远排在 `22.22.2` 前面。症状是运行时在 import 阶段崩，且没有告警。自查：

```bash
node scripts/pick-node.js --print-all
```

`dev.sh` 的每个阶段都会打印耗时：

```
   [探测 Node.js] 569 ms
   [探测 MSVC] 1126 ms
   [MSVC 环境] 323 ms
   [cargo check] 13846 ms
   [总计] 17162 ms
```

**导入静态检查。** `vite build` 只做语法转换，不解析名字。漏掉一个 `computed` 导入，或改了导出名忘了改调用方，构建都会通过，运行时才白屏。

```bash
npm run check        # 导入检查 + SFC 编译 + 全部单元测试
npm run lint:imports # 只跑导入检查
npm test             # 只跑单元测试
node scripts/lint-imports.js src/App.vue src/components/FileList.vue
```

两项都是秒级：Vue 响应式 API 的使用 vs `from "vue"` 导入表；本地模块具名导入 vs 对方的 `export`。

`jsdom` 锁在 `~28.1.0`。jsdom 30 要求 node `^22.22.2`。`undici` 7.x 声明 `engines: >=20.18.1`，纸面上 22.12.0 受支持，但是声明不是保证。实测 jsdom 30 在 22.12.0 上产生 45 条 EBADENGINE 且测试崩溃。启动器现在会按 `engines.node` 取最新版本；jsdom 留在 28，是因为升到 30 并在更新的 Node 上验证是另一件事。

## 前端测试

```bash
npm test
```

各套件挂在 `package.json` 的 `test` 脚本里。下面只记每个套件挡住的失效，以及写测试时踩过的恒绿陷阱。

- `scripts/rename-rules-check.mjs` — 批量重命名规则与两阶段执行，含失败回滚。静态断言钉住三个序号字段都走 `seqNumber`。只改实现、不改调用点时，纯逻辑断言仍会全绿。
- `scripts/seq-number-mutation.mjs` — 序号输入的变异测试。清空「步长」会让所有行同一序号，判重不触发，整批照常执行。脚本打印 `anchor found: N` 并断言 `N === 1`，跑完还原源文件。
- `scripts/selection-remap-check.mjs` — 选中态在排序 / 过滤后的重映射。选中态若按下标存储，重排后按 Delete 删掉的是另一个文件。
- `scripts/entry-key-check.mjs` — `entryKey()`。文件名只在单个目录内唯一。断言模板确实调用了 `entryKey`，只测纯逻辑时「改实现但模板仍写 `entry.name`」会全绿。
- `scripts/row-key-identity-check.mjs` — 用真实 `@vue/runtime-core` 跑 keyed diff。key 撞车时 Vue 的 `key -> 下标` map 被后者覆盖，节点复用错位一格，目录大小、缩略图、内联改名状态会贴到错误的行。原先文档称这会让改名输入框挂到错误文件上，实测推翻：输入框位置只由 `renamingIndex` 决定。身份重映射的 watcher 先于 `props.entries` watcher，残留缺口（`found` 排序下同引用 + 就地 `splice`）当前调用方不可达。
- `scripts/load-gate.test.mjs` — `loadLands()`。快速导航时先发后到的旧结果曾覆盖当前目录。发号排序（只有最新一次能落地）和 `inFlightLoads` 的同 key 折叠互斥：A→B→A 时回到 A 的请求被折叠，A 的首个请求又被 B 的序号作废，谁都不落地。转圈不能复用落地判据，归属由 `createSpinner()` 单独记。
- `scripts/preview-gate.test.mjs` — `previewLands()`。HEIC 解码要几百毫秒，按住方向键时先发的文件会后到。守卫要落在每一个 `await` 之后。作废一个已经产出资源的结果时，必须把 blob revoke。`releaseHeicUrl()` 必须在加载入口调用，不能只在 HEIC 分支里。
- `scripts/autoplay-gate.test.mjs` — `arm()` / `claim()`。`VideoPreview` 曾在 `ended` 时自己把 `pendingAutoplay` 置真，父组件拒绝换曲后标志永远悬着，此后手动点选任何视频都会自动播放。按路径校验拦不住。谁决定，谁置位。消费点必须在所有分支的共同入口，且在 `isExternalOnly` 提前 return 之前。`claim()` 无论命中与否都清空。`await entryPath(...)` 期间用户可能已关掉预览，撤销做在 `closePreview` 里的 `arm(null)`。
- `scripts/sfc-check.mjs` — 把 `src/components/*.vue` 过一遍 `@vue/compiler-sfc` 的 `parse` + `compileScript`，挂在 `npm run check` 里、先于 `npm test`。其余套件把 `.vue` 当文本读，抓不到重复声明。`parse()` 不报重复声明，`compileScript` 才报。传给编译器的 `id` 用正斜杠。变异还原只写回内存里的原文，不要 `git checkout -- <file>`，那会把同一轮尚未提交的修复一起回滚。
- `scripts/subtitle-gate-check.mjs` + `scripts/subtitle-gate-mutation.mjs` — `begin()` / `lands()`。字幕探测要串四次 await，旧链 resolve 时会把旧目录的字幕推进新文件的轨道列表。`detectSubtitles` 若在 `listDirectory` 之后才读文件名，dir 取自旧文件、base 取自新文件。快照必须在 await 之前取。这里可以用「意图身份」，因为字幕探测没有同 key 折叠；`loadGate` 有折叠，所以那边不能用序号。`begin()` 必须无条件调用，包括不探测字幕的分支。共享状态只在全部 await 之后一次性提交。
- `scripts/subtitle-autoselect-check.mjs` + `scripts/subtitle-autoselect-mutation.mjs` — `autoSelectTrackId()`。同目录的别家 `.srt` 仍作为未命中候选留在下拉框供手动选，但**绝不自动展示**：旧规则 `if (t.matched || selectedTrackId.value === null)` 会在当前视频正在 ASR、还没有同名 `.srt` 时选中第一条别家字幕，把无关视频的字幕铺到画面上。只有 `matched` 轨道可自动选中；重探测时保留此前手动选中且仍存在的轨道。
- `scripts/tab-style-check.mjs` / `scripts/tab-style-mutation.mjs` — 标签页「当前页 vs 锁定页」的高亮判据。**纯视觉 bug 没有异常、没有报错，测试全绿和 bug 还在可以同时成立** → 判据必须落到「用户能不能分辨」：脚本解析 `style.css` 的四套主题变量 + `TabBar.vue` 的真实规则，把 `color-mix()` 按 CSS Color 5 的规范真算一遍（百分比不足 100% 时 alpha 要乘 `1 - leftover`），再算当前页与锁定页底色的 CIE76 ΔE（阈值 12，≈2.3 才是「刚好可辨」）与当前页上的文字对比度（阈值 4.5，WCAG AA）。静态断言另外钉住：锁定态规则不得声明 `background`（染底色＝看起来像被选中）、必须带 `:not(.active)`（否则盖掉当前页）、底边是虚线（与当前页的实线分属两条通道）。变异臂 7 个全部必须被抓 —— 包括「染了但浓度很低」这种光看「有没有染」抓不到的退化。
- `scripts/tab-drag-check.mjs` / `scripts/tab-drag-mutation.mjs` — 标签页拖动排序的判据与变异。**落点判定必须与被拖的那个自己无关**：候选矩形里要先剔掉它，否则下标整体错位；中线归左半边会让「刚好拖到中间」插到目标前面。变异臂 14 个（改阈值语义、漏排除被拖者、永远插最前/最后、忘了从原位移除、上界差一、复制标签页而非搬动、拖完 click 不抑制、指示线算错标签页、凭空多复制一个标签页）全部必须被抓。**恒绿陷阱**：断言「路径多重集不变」而不是「路径顺序不变」是恒真的 —— 那样抓不住「复制标签页」；jsdom 建模必须派发完整手势 `pointerdown → pointerup → click`，只派 `click` 会让上一轮拖动留下的 `suppressClick` 把这次点击吞掉，看起来像「点击失灵」。
- `scripts/preview-request.test.mjs` — 打开预览的入口守卫。四个入口都要先 `await entryPath(...)`。`showFilePreview` 若在 await 之后才读 `activePanel`，期间按 Tab 会把预览挂到已经离开的那一侧。快照记源面板、活动面板、目录、条目身份，四项全等才落地。空快照必须判为不可落地。纯逻辑断言抓不住「删掉守卫调用」，所以额外数调用点。
- `scripts/keyboard-text-check.mjs` — `classifySelectAll` 与 `selectAllPreviewText`。带对照臂：旧守卫（只判 `INPUT`）必须露馅。
- `scripts/ime-guard-check.mjs` — `isImeKeydown`。对照臂钉住去掉守卫后 18 个 `list.*` 绑定会被认领。静态断言守卫早于第一个 `matches()`。jsdom 不实现 `isContentEditable`，脚本显式补种。
- `scripts/global-keydown-check.mjs` — 全局 keydown 监听器必须具名，并在 `onUnmounted` 里用同一引用移除。匿名箭头会在 HMR 时叠监听。存在即可型断言会漏掉 `if (false && matches(...))`，要用 `conditionOf()` 反查条件。
- `scripts/delete-scope-check.mjs` — `onDelete` 逐项 await，期间 `entries` 已是新目录的列表。`remainingCount` 必须用快照算，不能改成「切走了就不 emit」。判据是目的地还是不是它：A→B→A 折返时迟到的删除应该落地。抽函数体必须先配平圆括号跳过参数列表，`onDelete(targets, opts = {})` 的默认参数里就有花括号。
- `scripts/ctx-menu-gate-check.mjs` — 右键菜单在 `ensureArchiveTools` / `entryPath` / `isExecutable` 三个 await 之后才提交 `ctxEntry` / `ctxIsExecutable` / `ctxMenu`。慢的右键会接管快的那次菜单，点重命名改的是另一个文件。意图身份用对象 token，不用自增序号。关闭语义（`gate.reset()`）必须和落地判据分开，否则 `handleCtxSelect` 第一行的 `closeCtxMenu()` 会把自己作废。路径快照要透传到六个 action。逐个查 await 的边界要收到下一个 `await` / `catch` / `finally`，收到函数末尾会把 `catch` 里的复核算到前一个 await 头上。
- `scripts/config-writer-check.mjs` — 同 name 的写入 FIFO。后端 Mutex 解决不了顺序，变异去掉锁后「并发写不产生拼接文件」仍然全绿，因为 `write_atomic` 已经保证每次写完整。乱序测试的延迟若随 body 变长，短的会先完成，反例根本没发生。要先断言「无串行化确实会落地过期值」。
- `scripts/preview-extensions-check.mjs` / `preview-extensions-mutation.mjs` — 五种预览类型的后缀映射。纯函数表钉住默认值、`""` 无后缀哨兵、旧配置迁移、`serialize → parse` 往返；静态断言钉住四个消费点确实都调 `previewKindOf()` 且没有本地副本（否则纯函数全绿也挡不住「调用点没接上」）。11 个变异分别去掉跨类型冲突守卫、去重、首个命中优先、哨兵等，必须全部被抓。
- `scripts/format-size-check.mjs` — 体积格式化曾经有 8 份副本。2 TB 在预览里显示 `2.0 undefined`，在列表里显示 `2.0 TB`。索引要双向钳制（小于 1 字节时 `log < 0`）。`Number.isFinite` 与 `<= 0` 要在取对数之前。静态断言要先剥注释，否则文档里的 `Math.log` 会让断言自己判自己过。
- `scripts/format-duration-check.mjs` — 时长 / 码率的格式化。语义原样从 `VideoPreview.vue` 的本地 `fmtTime` 搬进 `src/format.js`，搬动的风险是**行为悄悄变了**（小时位没了、负数不再归零、码率按 1024 换算），而这类改动编译得过、屏幕上也不报错。所以对照臂把旧 `fmtTime` 逐字复刻下来，23 个输入逐一比对（含 `undefined` / `null` / `NaN` / `Infinity` / 负数 / 字符串）。静态断言盯住两个调用点都从 `format.js` 导入、且没把本地实现粘回来 —— 判据不能是「没有 `padStart`」，属性窗口自己的 `formatDate` 合法地用了它，要抓的是时长那套（自己算 `3600` 小时位、`/ 60` 分钟位）。8 个变异臂（含「把本地 `fmtTime` 粘回来」）必须全部被抓。
- `scripts/file-properties-check.mjs` — 属性窗口的跨文件接缝。视频元数据那条链有五环（后端探测 → `FileProperties.video` → IPC → 窗口渲染 → 兜底文案），断掉任何一环的症状都是「窗口里看不到视频信息」，用户分不清是接线断了还是真没数据。**恒绿陷阱有三处**：① `mod videometa;` 被注释掉后正则照样匹配 —— `lib.rs` 要剥注释，且断言认行首；② `includes("视频信息")` 会被兜底区块的标题「图像 / 视频信息」满足，模板里的 HTML 注释也要剥 —— 判据得精确到 `<div class="block-title">视频信息</div>`；③ 「文件里出现过 `info.value?.video`」会被 GPS 那行满足，判据必须只看 `video` 的 computed 那一行。18 个变异臂。
- `scripts/node-pick-check.mjs` — `pick-node.js` 的版本决策。`realIo()` 漏掉 `readFile` 时，`engines` 被空 `catch` 吞掉，测试仍全绿。要故意把 `engines.node` 改成一个违反约束的版本。`console.error` 改成 `console.log` 的变异，在本机没有告警可发时也是恒绿，所以改成真跑 CLI 并检查 stdout 恰好一行。
- `scripts/docx-sanitize-check.mjs` — 见上文 [docx 与 CSP](#docx-与-csp)。对照臂要求旧黑名单至少漏掉 3 个（实测 17/33）。断言解析回 DOM 查属性，不比对输出字符串。

## 后端测试

在 Git Bash 里运行（`scripts/cargo-check.sh` 会配置 MSVC）：

```bash
cargo test --lib
cargo test --lib overwrite_tests
```

覆盖 `glob_match`、`executable_kind` / `has_pe_header` / `script_has_command`、窗口几何 `resolve`、地址栏 `%VAR%` 展开、文件覆盖策略、原子替换、配置落盘、递归守卫，以及视频元数据探测（`videometa::tests`）。

**视频元数据的样例是自己造的。** 没有现成的 MP4 / MKV / AVI / FLV 可用，测试里手拼字节：`box_of()` 造 ISO BMFF 的 box 头，`cat()` 把几个 box 头尾相接。**这里踩过一个坑**：第一版的 `minf` 多套了一层（`minf` 里再放一个 `minf`），结果 `stsd` 根本走不到，测试报「视频编码读不出来」—— 看着像解析器坏了，其实是样例造错了。定位方法是临时加一条测试把 box 树递归打印出来看形状。**造样例的字节序不能猜**：ISO BMFF 是大端、RIFF 是小端，`tkhd` 的宽高是 16.16 定点数（`1920 << 16`），`stsd` 的条目里宽高在偏移 32 / 34。测试期望的分辨率是 1920×1080（`tkhd` 的显示尺寸），不是 `stsd` 的 1280×720 —— 这是有意的：`tkhd` 才是与资源管理器一致的那个。

**`cargo check` 查不出测试代码的编译错误。** 它不编译 `#[cfg(test)]` 模块，`cargo test --lib` 才是唯一能发现测试代码问题的路径 —— 第一版的 `box_of` 参数类型写错（`&[Vec<u8>]` 传给了 `&[u8]`）就只在这一步暴露。

**`meta` 有两种形态，判据不能写死。** ISO BMFF 的 `meta` 可能是 FullBox（前面 4 字节是版本 / 标志），也可能是裸容器。第一版的判据是「读 meta 体前 8 字节，若第 4..8 字节是 `hdlr` 就是 FullBox」—— 这在**两种形态下都会命中**，于是裸容器被当成 FullBox 而白白跳过 4 字节，里面的 `ilst` 全读不到。症状是**静默的**：属性窗口里「视频标签」区块直接空掉，不报错、不崩。两种形态都有真实文件在用（iPhone 录的 MOV 多为 FullBox，老的 QuickTime 文件是裸容器），所以现在改成两种起点都试，谁解出内容用谁。回归测试两种形态各跑一遍 —— 只测一种的话，另一半的文件仍然会静默丢标签。

**地址栏 `%VAR%`。** 手输 `%USERPROF`（漏了收尾 `%`）时，旧实现返回 `%`，后面的字符被吞掉，用户看到的是「路径不存在」。未闭合则原样保留。`%%` 是字面量，展开成空串会让路径凭空消失。未知变量仍展开为空。查找以参数注入（`expand_env_vars_with`）。「wrapper 仍读真实环境」这条，把实现改成硬编码返回值时行为测试仍全绿，因为测试自己 `set_var` 设了值。补了 `include_str!` 静态断言，needle 用 `concat!` 在运行时拼，否则判据文本会被自己读回来。

**配置落盘。** 完整性与顺序各在一侧，见上文。第一版在后端加了按 name 的 Mutex，去掉锁重跑，「并发写不产生拼接文件」仍然全绿。并发测试用 8 个不同长度的 body，40 个写线程与 1 个读线程对打，并断言读者确实观测到了内容。

**覆盖写与递归。** `cargo check` 查不出竞态、丢数据和泄漏，这些缺陷类型是正确的。写完测试要把修复回退成旧写法重跑一次。本机沙箱会拦截 reparse point 的创建与读取：从 Bash 通道 `symlink_dir` 可能返回 `Ok` 却没建出链接。写涉及链接的测试必须先断言前提，否则 skip。同一个 `code = 5`：沙箱里是「无法验证」，在 `dev.sh` 里出现则是代码有 bug（当时是 `GENERIC_READ` 多要了权限）。

Windows 文件系统 API 的语义不要靠推理。`Path::is_dir()` 是否跟随链接、`file_type().is_symlink()` 对 junction 返回什么、`MAX_PATH` 在第几层兜底，都要在本机建真实样例。曾有一处「junction 会导致栈溢出 abort」的结论是错的：实测 `is_symlink()` 返回 `true`，不会崩，只是产出约 30 层幽灵目录。

## 本地发布构建

```bash
npx tauri signer generate -p mini-tc-updater -w src-tauri/keys/mini-tc.key
bash scripts/release/build-release.sh
```

产物在 `scripts/release/out/`，包含 `.msi` 和 `latest.json`。打 tag 触发 GitHub Actions 的步骤见 [README](README.md#发布新版本)。

### CI 上的 NSIS 工具链预取

`tauri-bundler` 在「打安装包」这一步才去 GitHub Release 下载 NSIS 工具链，且是**单次请求、没有重试**。GitHub 的资源 CDN 偶发 504 时，整条发布流水线会在编译完 6 分半之后挂在最后一步：

```
Error failed to bundle project: `http status: 504`
```

失败点会在 `nsis-3.11.zip` 与 `nsis_tauri_utils.dll` 之间漂移 —— 说明是链路抖动而不是文件缺失，单纯重跑只是碰运气。

所以 `release.yml` 在 `npm ci` 之后、构建之前先跑一步 `scripts/ci/prefetch-nsis-toolchain.mjs`：把工具链下好、按 bundler 自己的 SHA1 校验、放到 bundler 期望的位置，bundler 检测到文件齐全就完全跳过下载。

几个不显然的点：

- **下载地址与 SHA1 从 CLI 二进制里读，不写死。** `@tauri-apps/cli` 的原生二进制里带着 bundler 那份常量（Rust 常量按声明顺序落盘，URL 后面紧跟哈希）。读出来就不用在升级 CLI 时手工同步 NSIS 版本号；读不到才退回脚本内的兜底常量。
- **两个平台要的文件不一样。** bundler 里 Windows 用 `#[cfg(target_os = "windows")]` 那份必需文件清单（完整 NSIS），非 Windows 只要插件 DLL（NSIS 本体用系统装的 makensis）。Windows 下压缩包约 2.4 MB，非 Windows 只要 34 KB 的 DLL。
- **工具目录必须和 Rust 侧 `dirs::cache_dir()` 对齐**：Windows 是 `%LOCALAPPDATA%\tauri`，macOS 是 `~/Library/Caches/tauri`，Linux 是 `$XDG_CACHE_HOME/tauri`。算错了 bundler 根本不会去那儿找，预取等于白做。
- **插件 DLL 要在解压之后单独放。** NSIS 压缩包里没有 `Plugins/x86-unicode/additional/nsis_tauri_utils.dll`（bundler 也是单独下载的）。而 bundler 的检查是「必需文件齐全 **且** 插件哈希正确」，两者缺一不可。
- **失败不致命。** 预取失败只告警并继续，让 bundler 自己再试一次官方源。这个步骤只能让构建更快更稳，不能把本来能过的构建搞挂。

这个脚本跑在 CI 上，坏了的表现是「发布挂掉」而不是「测试报红」，所以配了成对的 check / mutation 脚本（`scripts/ci/prefetch-nsis-toolchain-{check,mutation}.mjs`），验证解压、目录穿越防护、必需文件清单、路径解析这几处最容易出错的逻辑。

## 目录结构

```
mini-tc/
├── src/                      # Vue 前端
│   ├── App.vue               # 主双面板布局 + 菜单栏
│   ├── main.js               # 应用入口（含启动屏计时）
│   ├── api.js                # Tauri invoke 封装
│   ├── paths.js              # entryPath / entryKey / minitc://search/{id}
│   ├── style.css             # 全局样式与 4 套主题变量
│   ├── shortcuts.js          # 快捷键注册表
│   ├── keyboardText.js       # isTypingTarget / classifySelectAll / isImeKeydown
│   ├── startupFocus.js       # 启动焦点判据 + 活动面板名校验（纯函数）
│   ├── bookmarks.js          # 书签 store
│   ├── viewState.js          # 视图状态 store（含活动面板 / 预览恢复）
│   ├── previewExtensions.js  # 五种预览类型的后缀映射（纯函数，唯一数据源）
│   ├── previewConfig.js      # 该映射的 reactive 单例 + 落盘 / 迁移
│   ├── alwaysOnTop.js        # 窗口置顶
│   ├── heicDecoder.js        # HEIC 主线程侧
│   ├── heicDecode.worker.js  # libheif wasm → RGBA
│   ├── dedupRules.js         # 重复文件的保留项 / 待删清单
│   ├── configWriter.js       # 同名配置写入的顺序
│   ├── format.js             # 体积 / 时长 / 码率的格式化（唯一实现）
│   └── components/
│       ├── FilePanel.vue
│       ├── TabBar.vue
│       ├── PathBar.vue
│       ├── BookmarkMenu.vue
│       ├── FileList.vue
│       ├── FilePreview.vue
│       ├── VideoPreview.vue
│       ├── ContextMenu.vue
│       ├── SettingsDialog.vue
│       ├── GeneralSettingsDialog.vue
│       ├── SearchDialog.vue
│       ├── DedupDialog.vue
│       ├── FilePropertiesDialog.vue
│       └── ShortcutsDialog.vue
├── src-tauri/
│   ├── src/
│   │   ├── lib.rs            # Tauri 命令
│   │   ├── dedup.rs          # 按内容比较
│   │   ├── atomic_file.rs    # 原子写
│   │   ├── search_log.rs     # 搜索诊断日志
│   │   ├── imagemeta.rs      # 图像元数据（EXIF / GPS）
│   │   ├── videometa.rs      # 视频元数据（容器 / 编码 / 标签）
│   │   └── window_state.rs   # 窗口几何
│   └── tauri.conf.json
├── scripts/                  # 前端检查与发布脚本
├── package.json
└── vite.config.mjs
```
