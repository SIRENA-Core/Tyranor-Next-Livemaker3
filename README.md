# LiveMaker 3 for Tyranor Next

当前外测版本为 0.9.1，使用独立 APK 接入 Tyranor Next。这个 Android 运行时模块已验证 kmt 的《タマシイ横丁》Ver.1.02 双结局、《彼のおもいで》Ver.1.01、官方样例《GTE・SP》的学校和商店街路线、中文 LiveMaker Pro 作品《献给精灵神的祭品巫女》的标题/开场/地图/旅馆/战斗/商店/角色名库/原作存档与缩略图流程，以及 942 MB 商业作品《死月妖花～四月八日～》Ver1.16.19.17 的开场、8 页注意事项、标题菜单、章节地图、第一章对白分支与 Android 实机音频/自动存档流程。Tyranor Next 扫描和管理游戏，模块里的 Rust 解释器直接从 VF 封包读取 LiveMaker 编译后的剧情脚本。附带的原创短篇 **Tidal Signals** 有一张港口背景、一次选择和两个不同结局。

0.9.1 的主要变化：Android 端原生 GAMESAVEDATA 导入调试菜单（可直接从后期存档进入城镇商店，已在模拟器完成购买验收）、LiveMaker 原生 GAMESAVEDATA 存档导入与 `inspect-save`/`jump-save` 调试命令（可直接从后期存档进入城镇商店）、开发者 jump 命令（从任意 chart 启动，用于后期地图/商店调试）、轮询演出中的可点击组件（骰子/老虎机小游戏）、系统本地时间变量（存档标题日期）、按钮式确认对话框（OK/取消）接入宿主输入层、原作 22 槽存档与读档完整往返、（GameSave/GameLoad/GetSaveCaption 到模块原生槽位）、数据库直访与 TpWord 动态名字（角色名库）、SaveScreen/runimage 虚拟截图资源、战斗/深层流程兼容（未声明变量按空值降级）、LiveMaker Pro 加密封包（TScramble）读取、旧版 TpWord 100–105、GBK 工程字符串回退、多维数组、空菜单容错和 Android 外部字体/PUA 字形加载；场景切换支持淡入淡出过渡，多帧 GAL 的帧选择与自动播放可用；Tile、滑条、量表、滚动条、字幕和备忘录等组件开始参与渲染；遇到尚未实现的指令或文字修饰时改为记录警告并继续，不再中断整个场景；存档格式升到 v3，并修复了失败输入会污染重放缓存的问题。

游玩时以黑色留边保持游戏画布比例，对白和选项绘制在游戏画面中。轻触对白翻页，图像式选项和可点击文本链接可以直接点。右上角游戏菜单或安卓返回键可调出对话历史、存档、读档、导入原生存档、退出。文字输入时会出现系统输入框。

## 在手机上试玩

1. 安装 Tyranor Next 和收到的外测包 `LiveMakerRuntime-0.9.1.apk`。如需自行构建，可按下方构建说明生成调试 APK `build/LiveMakerRuntime.apk`。模块支持 ARM64 和 x86-64，最低 Android 8。外测包使用专用分发签名。从 0.5.0 或更早的调试包升级到外测包时，先备份游戏目录的 `livemaker-saves`，再卸载旧模块、安装新版，并在宿主重新启用。
2. 将样例 `TidalSignals.zip` 解压到手机本地存储。也可以从仓库的 `demo/` 目录复制两个样例文件到 `Games/Tidal Signals/` 目录。[game.dat](demo/game.dat) · [livemaker.runtime](demo/livemaker.runtime)
3. 在 Tyranor Next 的「工具 → 引擎模块管理」启用 **Livemaker3-Tyn**。在扫描目录中添加上例的父目录 `Games`，然后重新扫描。
4. 从游戏库打开新出现的 Plugin 条目。首次打开时按提示授予模块游戏文件访问权限。轻触游戏画面翻页，再直接点选去灯塔或留在码头。

模块通过 Tyranor Next 的第三方 APK 协议 v1 接入。该协议按文件名匹配，所以模块同时要求 `game.dat` 和 `livemaker.runtime` 标记，避免把其他引擎常见的同名 DAT 归入 LiveMaker。标记只参与发现。运行时会检查封包内容，并从 `live.lpb` 读取标题和实际入口脚本。[上游第三方 APK 接入文档](https://github.com/Weiss-UltimateSavior/Tyranor-Next/blob/31fd2716ee6480db4a576dc760b67ff6adaaf858/docs/第三方APK运行时模块接入指南.md)

## 试玩《GTE・SP》

从 Human Balance 下载 LiveMaker 3 样例工程，用官方编辑器导出后运行生成的安装程序。将安装生成的 `game.ext` 和 `game.dat` 放在手机上的同一个游戏目录，加入 `livemaker.runtime` 扫描标记，再添加或重扫它的父目录。从游戏库打开后，点标题画面里的「はじめから」，再轻触游戏画面推进对白。首次开始后推进 27 次会出现地点地图，可以直接点击图中的地点。[官方工具与样例](https://livemaker.net/) · [扫描标记](demo/livemaker.runtime) · [验证记录](GTE-SP.md)

## 试玩《彼のおもいで》

从作者的 Freem! 页面下载 Windows Ver.1.01，解压后把游戏 EXE 原样复制到手机的一个新游戏目录，副本命名为 `game.dat`，再放入扫描标记。启用模块并扫描该游戏的父目录，打开条目后点击标题图上的「はじめから」。[作者发布页](https://www.freem.ne.jp/win/game/17905) · [扫描标记](demo/livemaker.runtime) · [兼容记录](KARE-NO-OMOIDE.md)

## 试玩《タマシイ横丁》

使用作者发布的 Windows Ver.1.02，把原 EXE 逐字节复制为游戏目录中的 `game.dat`，再加入扫描标记。在 Tyranor Next 启动游戏后点「初めから」。完成开场对白与三页教程后，点咖啡店椅子上的书包或桌上的玻璃杯，可以触发各自的特写和对白。[作者发布页](https://www.freem.ne.jp/win/game/18882) · [扫描标记](demo/livemaker.runtime) · [兼容记录](TAMASHII-YOKOCHOU.md)

## 音频和存档

音乐和音效从游戏包读取。脚本可以设置循环、音量和淡出，或等待一个音效播放完成再继续。切到后台会暂停声音，回到前台后继续。

到达对白或可点击的探索场景时，打开右上角游戏菜单，点「存档」并选择槽位。下次从 Tyranor Next 重新打开游戏，可以直接在标题页从游戏菜单选择「读档」恢复。每款游戏有三个槽，覆盖旧档时会再次确认。文件保存在游戏目录的 `livemaker-saves/`，模块向 Tyranor Next 声明了这个存档目录。存档绑定游戏数据并校验场景摘要，读档会从头播放该处的循环音乐，并跳过已经播放的短音效。

模块存档现已升级为 v4 VM 状态快照格式（记录完整变量表、调用栈、对象树、菜单、定时器/运动、音频循环与数据库状态，并结合定时帧索引与完整场景摘要校验），同时向下兼容读取旧版 v1–v3 输入重放存档，彻底解除原有 4096 步 / 128 KiB 输入历史上限。封包较大时按文件大小、修改时间和 inode 缓存摘要，避免每次存档都重新哈希整个游戏。原作剧本中的 `GameSave`/`GameLoad`/`GetSaveCaption`/`ListSaveCaption` 已桥接到 `<game>/livemaker-saves/native/` 的 v2 快照槽位（向下兼容 v1 重放槽位；`ListSaveCaption` 支持写回槽号与标题输出数组，`GameSave` 支持按编译期 `page`/`label` 恢复点捕获快照并跳转恢复）。Windows 原版 `save.dat`（`GAMESAVEDATA` v200–v202）支持通用只读导入，自动解码变量表、调用栈与恢复点，Android 端已提供常规「导入原生存档」菜单且导入后可直接通过快照继续存档；写回 Windows 原版 `save.dat` 仍为可选项。[实测记录](KARE-NO-OMOIDE.md)

## 当前兼容范围

- 可读取内嵌目录的单文件 VF、独立 EXT 索引配 DAT 布局以及 `.001`..`.099` 分卷与 >4 GiB 64-bit 偏移的大尺寸 VF 封包。命令行工具也可读取尾部附加 VF 的 EXE。已验证的编译脚本版本为 LSB 117。
- 可读取 LiveMaker Pro 加密成员（压缩方式 2/3，含 TScramble 分块重排与 zlib）；工程元数据在 CP932 解码失败时回退到 GBK；TpWord 支持 100–105 版本（含 102 的无条件字段布局）。
- 支持多维数组（`SetArray(var, rows, cols)` 与多下标 `DimTo`）、宽松的 VarNew 初始值转换和空菜单；Android 可从游戏目录加载自带 TTF/OTF，用于 CP932/PUA 字形。
- GAL 支持 Gale105、Gale106 和 GaleX200 图片，包括 JPEG 颜色面与 zlib 透明通道、4-bit/8-bit 调色板（含奇数宽 4-bit 跨帧/块内拷贝）与帧级 `TransColor` 色键、随机化分块/扫描线反混洗、多帧图像与跨帧图块。剧本通过 `Index`（`PR_INDEX`）属性显式选帧时会固定显示指定帧；未显式控制的多帧图像按约 100 ms/帧自动播放。Android 按场景坐标叠加背景、头像和窗口素材，图像式菜单可读取二进制 LPM 和 XML v200 LPM，按原始坐标显示可点击的按钮与探索热点（并支持 `PR_ONLBTNUP`/`PR_ONLBTNDOWN`/`PR_ONMOUSEIN` 交互组件与 `PR_IGNOREMOUSE` 过滤）。
- 场景 `Flip` 支持交叉淡入淡出、方向擦除、水平/垂直百叶窗、中心虹膜/方框、水平推入与灰度规则遮罩转场；`PropertyMotion` 支持按帧采样与多曲线缓动插值；LiveCinema 106–113 可解析 kind 0/1/2/4 轨道与 `prev_track` 关键帧时间轴，支持位移/矩形/透明度/颜色插值与多帧动画回放。
- TpWord 富文本支持 Decorator 样式表（前景色/阴影/描边、字号、字体、粗/斜/下划线/删除线、Ruby 注音）、`Word::Div`/缩进排版、内联图片（glyph 9）、可点击文本链接（`Input::Link`）与打字机逐字显示。
- 历史回放与已读系统支持 `CallHist (0x1D)`、`ClearHistory (0x16)`、`FormatHistory (0x3A)`、`ClrRead (0x2F)` 与已读位置追踪，Android 端提供「对话历史 / Backlog」滚动弹窗与游戏菜单入口。
- Tile、滑条、量表、滚动条、字幕、CG 字幕和备忘录会按场景属性渲染；`Slider`/`Scrollbar` 支持触控点击与拖拽预览，松手后通过 `Input::Slider` 更新组件值并触发 `OnNotify`/`OnRelease` 回调；角色/背景等对象继续使用原始坐标与透明度。
- `SaveScreen`/`CopyFile` 虚拟截图支持 `mem:`/`runimage/` 内存缓存与 `save:` PNG 持久化、单边等比缩放，以及 `back = TRUE` 时的后台缓冲图层快照。
- 支持 `Movie (0x0C)` 视频叠加播放（Android 端通过 `TextureView` + `MediaPlayer` 从 VF 封包内存直读，遇系统不支持的 WMV3 等编解码时对一次性片头自动跳过）、`ParticleNew (0x24)`、`FireNew (0x25)`、`MapImgNew (0x30)` 与 `WaveNew (0x31)` 特效/表面图层，并纳入 `VmSnapshot` 持久化。
- 支持剧本中的定时静止画面及连续片尾卡。支持音乐、音效和模块内存读档。运行时支持完整数据库建表、宽容 TSV 导入（含 `cha`/`chr`、512 列及换行还原）、表枚举、直访与游标遍历/修改操作，以及 `InsertArray`/`DeleteArray`/`CopyArray`/`SetArray` 保留元素维度重塑。
- 正常交互通过单步会话推进（无 4096 步历史上限），新存档统一写入 VM 状态快照并可即时还原；读入旧版 v1–v3 存档时仍保留输入重放兼容。

### 明确不支持

- Android 系统 `MediaPlayer` 不支持的私有/老旧视频编解码（如 WMV3，目前遇到此类一次性片头会自动平滑跳过而不中断游玩）。
- 桌面 CLI 端的 `SaveScreen` 像素抓取（Android 端已落地 `mem:`/`runimage/` 内存截图与 `save:` PNG 缩略图管线）。
- Windows 原版 `save.dat` 写回（当前 `save.dat` 已支持 v200–v202 通用只读导入并自动定位恢复点，导入后可通过模块快照存档持久化；原生槽位支持 0..=999）。

## 在电脑上验证或构建

以下命令从本目录执行。桌面运行需要 Rust 和 Cargo。构建 APK 还需要 Python 3、JDK、Android SDK Platform 36、Build Tools 36.0.0、Android NDK 以及 Rust 的 `aarch64-linux-android` 和 `x86_64-linux-android` 标准库。`tools/build-native` 会自动识别 Linux 或 macOS 的 NDK 预编译工具链，可通过 `ANDROID_NDK_HOME`、`ANDROID_NDK_ROOT` 或 `LIVEMAKER_NDK_VERSION` 选择 NDK；Cargo 缓存、构建产物及调试签名默认保存在 `build/` 下。`tools/package-demo` 使用 Python 3 生成 `build/TidalSignals.zip`。

```sh
tools/cargo-local test --locked
tools/cargo-local run --locked -- list demo
tools/cargo-local run --locked -- eval demo
tools/cargo-local run --locked -- eval demo next
tools/cargo-local run --locked -- eval demo next 0
tools/cargo-local run --locked -- eval demo next 1
tools/build-native
android/build-apk.sh
tools/package-demo
```

对外测试包使用 `android/build-apk.sh --release`。将 `LIVEMAKER_KEYSTORE` 和 `LIVEMAKER_KEYSTORE_PASSWORD_FILE` 设为签名文件和口令文件路径，`LIVEMAKER_KEY_ALIAS` 默认为 `livemaker`。`LIVEMAKER_VERSION_NAME` 和 `LIVEMAKER_VERSION_CODE` 可覆盖版本名与版本号（默认 0.9.1 / 22）。分发构建会校验签名和 ZIP 对齐，结果位于 `build/release/`。常规开发构建使用本地调试签名。

Android 构建读取 `ANDROID_SDK_ROOT`（也接受 `ANDROID_HOME`）和 `ANDROID_NDK_HOME`，可通过 `JAVA_HOME` 选择 JDK。桌面运行已随源码提供的 `demo/game.dat` 无需安装 Python 或下载原版制作软件。[样例生成与校验](demo/README.md)

Rust 的封包、脚本和安卓桥接代码在 [src](src)，模块描述、Android 启动入口与界面在 [android](android)。SDK、游戏制作工具和上游播放器均不包含在发布的 APK 与样例 ZIP 中。

## 验证记录

### 0.9.1 后续更新与实机验证

- **底层格式、视频特效与《死月妖花 1.16》实机验证**：桌面 `cargo test --locked` 共 **143 项通过**，`cargo check --all-targets` 与 `cargo check --locked --lib --target aarch64-linux-android` 零告警。补齐分卷/64-bit 大体积 VF 封包、乱序分块 GAL/GaleX200 与奇数宽 4-bit 调色板 GAL；落地 `Movie (0x0C)`、`ParticleNew (0x24)`、`FireNew (0x25)`、`MapImgNew (0x30)`、`WaveNew (0x31)` 的 Rust VM 与 Android `SceneMovie`/`StageView` 渲染；新增 `tests/gameplay_matrix.rs` 覆盖 RPG 战斗/商店/装备/道具、CLI `inspect-save`/`jump-save`/`play` 与交互特性矩阵；补齐 LiveMaker DB 游标 API、宽容 TSV 解析、`InsertArray`/`DeleteArray`/`CopyArray`、`SetArray` 保留元素重塑、`ListCompo` 类型与递归过滤、`SetProperty` 重命名、`PR_ONLBTNUP`/`PR_ONMOUSEIN`/`PR_IGNOREMOUSE` 与条件等待交互，打通 942 MB 商业大作《死月妖花～四月八日～ Ver1.16.19.17》从开场片头 → 8 条注意事项 → 标题菜单 → 章节选择 → 第一章正篇对话与分支的全流程，并在 MuMu Android 15 模拟器上用新构建的 `build/LiveMakerRuntime.apk`（`versionCode 23`，3,932,882 bytes，v2/v3 签名与 16 KB 对齐通过）完成 `Tidal Signals` 与《死月妖花 1.16》冷启动（264–448 ms）、音频播放及原生自动存档 `slot-150.json`（2.30 MB）实机验收。
- **富文本 TpWord、历史回放与动态演出**：落地 TpWord Decorator/Ruby/Div/内联图片/可点击链接/打字机速度管线；实现历史缓冲区、`CallHist (0x1D)`、`ClearHistory (0x16)`、`FormatHistory (0x3A)`、`ClrRead (0x2F)` 与已读位置追踪及 Android 对话历史弹窗；实现 `PropertyMotion` 多曲线中间帧缓动插值、`Flip` 几何擦除与灰度规则遮罩转场，以及 `LiveCinema106–113` 动态帧时间轴解析与多帧合成。
- **VM 状态快照与原生存档互通**：落地 `VmSnapshot`（Checkpoint v4 / Native Slot v2，向下兼容 v1–v3 / v1 重放）与无步数上限单步会话推进（已通过 5050 步模拟快照往返测试）；`GameSave (0x26)` 支持编译期 `page`/`label` 恢复点快照；`save.dat`（`GAMESAVEDATA`）支持 v200–v202 前置类型字节表与执行帧/调用栈解码（已用真实 v202 `save.dat` 槽位验证解出 429 个变量与 3 条执行帧），基于 `live.lpb` + `VarNew` 类型表移除 `CGBASEDIR`、`INIT_CHARTS` 与 `MAP_DISPATCHER` 硬编码；Android 端将原生存档导入转正为「导入原生存档」常规入口且支持导入后再存档。
- **交互与渲染修复**：补齐 `ListSaveCaption (0x86)` 输出数组写回、`SaveScreen` 后台缓冲快照与单边等比缩放、空存档名连续提交防调用栈溢出、GAL 调色板/帧级 `TransColor` 与 `PR_INDEX` 显式选帧修复，以及 `Slider`/`Scrollbar` 触控交互与回调闭环。

### 0.9.1 桌面与 APK

- 桌面：`tools/cargo-local test --locked` 共 110 项通过，`check --all-targets` 无警告。用真实封包复验《タマシイ横丁》Ver.1.02 标题与开场、《彼のおもいで》Ver.1.01 标题；设置/继续等系统菜单路径不再因 `SaveScreen` 等指令中断，而是记录警告继续。
- APK：`LiveMakerRuntime.apk`，versionName 0.9.1 / versionCode 22，约 3.5 MiB，SHA-256 `a9106c65dbbae3adf157230a3587925c6ae77589f035c578e8ac999c04f95815`，含 arm64-v8a 与 x86_64 库，APK Signature Scheme v2/v3 校验通过、16 KB ZIP 对齐通过。
- Android 15（arm64 模拟器）：原创样例两个结局均走通；在选项处存档后强制停止进程，重新启动并从槽位 2 读档可恢复选项。标题淡入的录屏逐帧亮度由约 3 升到 137，确认 `Flip` 交叉淡入生效；《タマシイ横丁》标题、开场对白和《彼のおもいで》标题、设置菜单均正常显示。
- 已知差异：设置菜单在 `SaveScreen` 被跳过后黑底（提示 `mem:__workscr.gal` 不可用），但文字与滑条图层仍可操作。

0.3.0 的通关记录和 0.4.0 的音频及存档验证见 [KARE-NO-OMOIDE.md](KARE-NO-OMOIDE.md)。0.5.0 的《タマシイ横丁》路线记录见 [TAMASHII-YOKOCHOU.md](TAMASHII-YOKOCHOU.md)。0.2.0 的开场验证和 0.2.1 的地点地图验证见 [GTE-SP.md](GTE-SP.md)。《献给精灵神的祭品巫女》兼容记录见 [PRINCESS-SACRIFICE.md](PRINCESS-SACRIFICE.md)，《死月妖花～四月八日～》兼容与实机验证记录见 [SHIGETSU-YOUKA.md](SHIGETSU-YOUKA.md)。以下是 0.1.0 原创短篇的历史验证结果。

已在 Android 11 模拟器使用 Tyranor Next beta 1.72 完成模块发现、样例扫描、启动和两个结局的交互测试。ARM64 库另经模拟器的 ARM 转译运行。

官方 Windows LivePlayer 在隔离的 Wine 环境中打开同一份游戏，读到项目与入口脚本。游戏窗口显示黑屏，因此原版对白、选项和结局的对照仍待完成。[原版播放器验证记录](demo/WINDOWS-VERIFICATION.md)
