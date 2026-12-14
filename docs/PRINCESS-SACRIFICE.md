# 《献给精灵神的祭品巫女 供牺姬菲娜的冒险之旅》Ver1.07

测试对象是中文社区流传的 LiveMaker 3 Pro 作品，游戏目录只作为本地测试数据使用，不随仓库或 APK 分发。

## 游戏结构

| 项目 | 内容 |
| --- | --- |
| 主文件 | `New.exe`，352 MB，PE32，尾部附加 LiveMaker VF 封包 |
| 引擎 | LiveMaker 3，VF 102，LSB 117，TpWord 102 |
| 画布 | 800×600 |
| 入口 | `ノベルシステム\START.lsb` |
| 条目 | 2876 个：261 个 LSB、2320 个 GAL、12 个 LCM、27 个 LPM |
| 加密 | 全部成员为 LiveMaker Pro 加密（压缩方式 2/3：TScramble 分块重排，部分叠加 zlib） |
| 文本 | 工程元数据是 GBK，脚本正文是 CP932/PUA 字形；游戏目录自带 `MSGothicM_0.ttf` 映射 892 个实际使用的 PUA 码位 |
| 存档 | 原作 22 个存档槽，使用脚本自定义的存档名和截图 |

## 兼容性改动

0.8.0–0.9.1 为运行该作补齐了以下能力：

- LiveMaker Pro 加密封包读取：TScramble PRNG、分块重排、加密 + zlib 组合。
- TpWord 100–105 解析：102 版没有 condition 字段，也没有 conditions/links 表；图片字形的 hover/margin 字段按版本读取。
- GBK 工程字符串回退：`live.lpb` 的标题/提示在 CP932 失败后用 GBK 解码。
- 多维数组：`SetArray(var, rows, cols)` 和带多个下标的 `DimTo` 读写，支持该作 10×1000、101×20、20×5 等表结构。
- 声明变量时按 LiveNovel 的变体语义宽松转换（例如 `VarNew __y 1 "T"` 不再中止）。
- 空菜单容错：Android 上没有 MIDI 设备时，游戏生成的空设备列表菜单不再让场景失败。
- Android 外部字体：启动时从游戏目录加载 `MSGothicM_0.ttf`（或目录内第一个 TTF/OTF），用于对白、选项、菜单和回退文本；缺失或损坏时回退系统字体。
- 商店/城镇：通过 `inspect-save`/`jump-save` 导入玩家提供的原生 `save.dat` 后期槽位，直接进入ノズ村并完成商店买卖验证（购买「药草」、金钱 2482→2462 G）；Android 端 0.9.1 曾以「原生存档导入（调试）」在模拟器完成同样的道具店购买流程，后续已转正为「导入原生存档」常规入口，自动定位恢复点并支持导入后继续存档。
- 战斗/深层流程：未声明变量按空值返回并记录警告；TpWord 动态变量名/下标、输入轮询和定时帧预算按游戏行为处理。
- 角色名库：实现 `DBDirectGetStr/Int/Float/Bool`（及 Set）直访与 TpWord 动态名字表达式，`DB名前代替` 查询出的「海伦司祭」「菲娜」等名字正常显示。
- `SaveScreen`/`CopyFile` 虚拟截图：抓取上一帧已显示画面为 Bitmap（支持单边等比缩放与 `back = TRUE` 后台缓冲快照），支持 `mem:`/`save:`/`runimage\` 资源名；`save:` 截图以 PNG 持久化到 `livemaker-saves/native-assets/`，用于存档缩略图。
- 存档界面与光标透明修复：`ListSaveCaption (0x86)` 支持写回槽号与标题输出数组；同表单回调未返回重入时自动安全退栈，解决连续提交空存档名触及调用栈上限的问题；补齐 GAL 调色板索引/帧级 `TransColor`、全 255 alpha 色键回退与 `PR_INDEX` 显式选帧，修复绿色光标/选择方块成因。
- VM 状态快照与原生存档升级：落地可序列化 `VmSnapshot`（Checkpoint v4 / Native Slot v2）与单步推进接口，打破 4096 步输入重放上限并支持 `GameSave (0x26)` 的 `page`/`label` 恢复点；`save.dat` 解码升级至 v200–v202 前置类型字节表 + 调用栈/执行帧提取，基于 `live.lpb` + `VarNew` 类型表移除 `CGBASEDIR` 与 `00000E83.lsb`/`00000FDC.lsb` 硬编码。
- 富文本、历史回放与动态演出：落地 TpWord 富文本修饰（前景色/阴影/描边、字号、字体、粗/斜/下划线/删除线、Ruby 注音、`Word::Div`/缩进、内联图片、可点击链接与打字机速度）、历史回放与已读系统（`CallHist`/`ClearHistory`/`FormatHistory`/`ClrRead` 及 Android 端「对话历史」弹窗，移除 `Word::History` 注入主文本框权宜逻辑）、`PropertyMotion` 多曲线中间帧插值、`Flip` 几何擦除与灰度规则遮罩转场，以及 `LiveCinema106–113` 动态帧时间轴与多帧合成。
- 媒体特效、大包格式与玩法回归：落地 `Movie (0x0C)`、`ParticleNew (0x24)`、`FireNew (0x25)`、`MapImgNew (0x30)`、`WaveNew (0x31)` 的 Rust VM 与 Android `SceneMovie`/`StageView` 渲染；补齐分卷/64-bit VF 与乱序/奇数宽 4-bit GAL；新增 `tests/gameplay_matrix.rs` 覆盖 RPG 战斗、商店、装备、道具使用及 CLI `inspect-save`/`jump-save`/`play` 自动化回归，并重新打包 `build/LiveMakerRuntime.apk`（v23）在 MuMu Android 15 模拟器上完成实机验证。

## 验证记录

### 桌面 CLI

- `eval GAME`：进入标题场景，标题、6 个选项、35 个图像层、17 个定时帧。
- `eval GAME 0`：进入开场旁白，中文正文正常输出（PUA 字形以码位形式保存在场景 JSON 中）。
- `play` 驱动 100 步：开场、第一张地图和热点菜单均可交互；热点 00/01/02 分支正常返回地图；热点 03 会进入原作存档界面（0.8.0 曾出现连续提交空存档名触发调用栈上限，现已通过事件回调退栈修复并补充回归测试）。
- 原作存档槽列表、存档名输入、取消/OK 均可显示；按钮式确认对话框现在通过宿主输入层呈现 OK/取消；`SaveScreen` 缩略图和 `mem:` 背景已支持。`GameSave`/`GameLoad`/`GetSaveCaption` 已桥接到 `<game>/livemaker-saves/native/` 的原生槽位：现已写入 v2 VM 状态快照（含 `page`/`label` 恢复点支持，向下兼容 v1 输入重放槽位）与缩略图，模块自身的 3 槽菜单存档亦升级至 v4 快照格式（兼容 v1–v3）。
- 170 步战斗驱动已打出「蝙蝠群被打倒了！」的胜利（会心一击 2 点伤害）；900 步自动 play 驱动覆盖标题→开场→地图热点→旅馆房间→状态页→书库→地下洞窟岔路→随机遭遇与战斗循环（攻击/技能/物品/防御/逃跑菜单，蝙蝠群战斗、受击与战败台词），无致命错误；到达「菲娜 LV1 / 所持金 30 G / HP 10 MP 10」状态。

### Android

- Android 15 arm64 模拟器（Pixel Tablet），APK 0.8.0。
- 标题画面、开场旁白、角色立绘/消息框、HP/MP 状态栏、地图、道具/技能/装备/统计/系统菜单、原作存档槽列表均正常显示。
- 标题与正文中的中文/PUA 字形由游戏自带字体正确渲染。
- 点击开始游戏后可以连续推进对白并进入地图；存档点会打开原作的 22 槽位界面和存档名输入框。
- 0.8.0 历史已知差异（供对照）：当时 `SaveScreen` 截屏存储尚未实现（0.9.1 已落地虚拟截图与原生槽位桥接）；鼠标/选择光标位置曾显示为绿色方块（相关 GAL 色键与 `PR_INDEX` 选帧缺陷已在源码修复并打入新版 APK，待对该作进行专项上机复验）。

## 尚未覆盖

- Android 已完成一次端到端往返：游戏内存档点保存到槽位 1（native/slot-0.json + 缩略图）→ 强制停止并重新启动游戏 → 读档列表显示「1. …神殿」→ 点击槽位弹出「1号存档读入」按钮对话框 → OK 后恢复到保存前的提示/地图场景。

- 战斗、商店、装备与道具使用已在 `tests/gameplay_matrix.rs` 中建立合成场景自动化回归，但该作中后期全部剧情分支与隐藏结局仍未做人工通关级逐项验收。
- Windows 原版 `save.dat` 写回仍待实现（当前支持 v200–v202 只读导入并在导入后以模块快照再存档）；长流程 VM 状态快照、`GameSave` 恢复点、富文本/历史回放/动态演出以及视频与特效渲染均已打入 APK v23，该作专项的 Android 新版 APK 逐页画面复验（如绿色光标修复效果）可按需补测。
