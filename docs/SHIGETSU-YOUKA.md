# 《死月妖花～四月八日～》Ver1.16.19.17

测试对象为商业 LiveMaker 3 作品《死月妖花～四月八日～》（Ver1.16.19.17），游戏目录仅作本地测试数据使用，不随仓库或 APK 分发。运行时遵循原汁原味的 LiveMaker 3 引擎语义，不挂载外部汉化 DLL 补丁。

## 游戏结构

| 项目 | 内容 |
| --- | --- |
| 主文件 | `死月妖花～四月八日～.exe`，942 MB，PE32，尾部附加 LiveMaker VF 封包 |
| 引擎 | LiveMaker 3，VF 102，LSB 117 |
| 画布 | 960×540 |
| 条目 | 9,230 个：542 个 LSB（约 34.5 MiB）、大量 GAL/LCM/LPM、93 份 TSV 数据库与 WMV/OGG 媒体 |
| 存档 | 游戏内自动存档使用原生槽位 150（`save.dat` 为 `GAMESAVEDATA` v202，含 429 个变量与调用栈帧） |

## 兼容性改动

为运行该作补齐了以下核心能力：

- **大体积封包与脚本预算**：支持 `.001`..`.099` 分卷与 VF 101+ 64-bit 偏移读取，脚本内存解压预算由 32 MiB 提升至 128 MiB，可一次性加载该作 542 份 `.lsb`（34.5 MiB）。
- **LiveMaker 数据库游标 API 与宽容 TSV 解析**：实现 `DBNext` / `DBPrev` / `DBFirst` / `DBLast` / `DBMove` / `DBBof` / `DBEof` / `DBGetVal` / `DBSetVal` / `DBAddRecord` / `DBDeleteRecord` / `DBCommit` / `DBRecordCount` 等完整游标与表操作（`0x58`–`0x6A`/`0x74`/`0x78`/`0x7A`/`0x7B`）及快照持久化；兼容大小写不敏感 `cha`/`chr`/`CHA` 字段类型、列宽 `0`、最高 512 列 TSV 表头及文本 `\n` 换行还原（保护 Windows 资源路径）。
- **数组与表达式语义**：实现 `InsertArray (0x43)`、`DeleteArray (0x44)`、`CopyArray (0x46)`；修复 `SetArray (0x15)` 重塑数组维度时保留已有元素；修复非数字字符串与整数混合比较回退为字符串比较，解决章节地图列表构建为空的问题。
- **对象重命名、`ListCompo` 过滤与鼠标/等待事件模型**：实现 `SetProperty` 对 `PR_NAME` 的对象重命名并同步子对象/属性运动引用；补齐 `ListCompo (0x20)` 组件类型与递归父容器过滤，避免消息框清理循环死锁；支持 `PR_ONLBTNUP (0x26)`、`PR_ONLBTNDOWN (0x25)`、`PR_ONMOUSEIN (0x68)` 悬停节点回退与 `PR_IGNOREMOUSE (0x51)` 遮罩过滤；支持顶层 `Exit` 转入事件循环等待，以及条件 `Wait` 暴露可点击遮罩（解决 `ロードシールド` 加载教程遮罩滞留）。
- **视频播放与原生槽位容量**：落地 `Movie (0x0C)` 与 Android `SceneMovie`（`TextureView` + `MediaPlayer` 内存直读），遇 Android 系统不支持的 WMV3 片头自动平滑跳过；Android `NativeSaveStore` 槽位容量对齐 Rust 端至 1,000（`0..=999`），完整承接槽位 150 的自动存档写入；修复右上角 `menuButton` 抢占方向键焦点问题。
- **原生存档解码**：`src/save.rs` 在该作真实 v202 `save.dat` 槽位 150 上验证解出 429 个变量与 3 条执行帧/调用栈。

## 验证记录

### 桌面 CLI

- `inspect-save`：成功解码真实 `save.dat`（v202）槽位 150 的全部 429 个变量与 3 条执行帧。
- `play` 端到端实测：
  1. 片头视频 `MOVIE\サークルロゴ.wmv` 正常推进并进入自动存档检测。
  2. 依次推进全部 8 页注意事项（`※この物語はフィクションです` 等）。
  3. 进入标题片头与主菜单，点击「最初から」触发加载教程遮罩（`ロードシールド`）并顺利关闭。
  4. 进入章节时间线地图，正常显示并点选 `過去へ馳せる夢`。
  5. 进入第一章正篇对话，连续推进剧情至分支选项（`とても驚いた` / `それより近い……`）并触发「リファレンス」系统解禁，全程零错误。

### Android（MuMu Android 15，arm64-v8a）

- 构建产物：`build/LiveMakerRuntime.apk`（`versionName 0.9.1 / versionCode 23`，3,932,882 bytes，v2/v3 签名与 16 KB 对齐校验通过）。
- 冷启动加载 942 MB 封包耗时 264–448 ms，运行内存 TOTAL PSS 145.9 MB，全程 `logcat` 零崩溃。
- `SceneMovie` 自动跳过 Android 系统原生不支持的 `MOVIE\サークルロゴ.wmv`（`TextureView` 正确收起为 `GONE`），不阻塞流程。
- OGG 音效与 BGM（`決定音.ogg`、`心臓の鼓動.ogg` 等）通过 `USAGE_GAME` 音频轨道正常播放。
- 自动存档成功落盘至 `livemaker-saves/native/slot-150.json`（2,298,062 bytes，完整 v2 VM 快照）。
- `StageView` 正常持有输入焦点，右上角菜单按钮可正常展开 `PopupWindow` 且不抢占方向键焦点。

## 已知差异与说明

- 该作片头与过场使用 WMV3（`.wmv`），Android 系统内置 `MediaPlayer` 不包含 WMV3 硬件/软件解码器；当前遇到此类一次性片头时会自动平滑跳过，保留正常游玩流程。
- 游戏附带的第三方汉化补丁（`live.dll` / `syyh_CHS.CPK`）依赖 Windows DLL 注入拦截，不在标准 LiveMaker 运行时支持范围内。
