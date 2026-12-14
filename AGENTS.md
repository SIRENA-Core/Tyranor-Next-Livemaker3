# 仓库规则（AGENTS）

本仓库是 LiveMaker 2/3 引擎 Rust 实现 **olivemaker3** 的 Android 外置宿主仓（`Tyranor-Next-Livemaker3`），供 Tyranor Next（下称 TYN）作为外置 APK 引擎按标准启动协议拉起。

## 当前状态（先读）

- Android 外置宿主（`com.tyranor.next.livemaker`，协议版本 `1`，`versionCode 1` / `0.1.0`）已完成实现，并通过桌面 Rust 单元测试（153 项）、JVM 协议契约测试（`LiveMakerLaunchRequestTest`）及本地 `arm64-v8a` Debug/Release APK 构建。
- 5 部真实作品与原创样例的历史兼容验收记录见 `docs/`；新版外置宿主经 TYN 端到端扫描识别与拉起游玩、双 ABI 真机/模拟器复验仍待补齐。
- 只报告实际执行过的构建、单测与运行检查；不得把已实现或已编译等同于兼容性验证，也不得把局部通过宣传为完整兼容。
- 运行结论必须注明模拟器或真机、作品版本与推进范围；没有证据就写「待验证」。

## 与 TYN 的固定契约（不要擅自改）

| 项 | 值 |
| --- | --- |
| 包名 | `com.tyranor.next.livemaker` |
| 入口组件 | `.LiveMakerLaunchActivity`（唯一 exported 组件，无 LAUNCHER 入口） |
| 运行组件 | `.LiveMakerActivity`（`exported=false`，`process=":game"`） |
| action | `com.tyranor.next.livemaker.action.RUN` |
| 标准 extras | `com.tyranor.next.extra.PROTOCOL_VERSION` / `ENGINE` / `GAME_ID` / `GAME_NAME` / `GAME_DIR` / `SETTINGS_JSON` / `LOCALE` |
| PROTOCOL_VERSION | `1`；缺失、非整数或小于 `1` 拒绝，大于 `1` 提示更新宿主 |
| ENGINE | 固定 `livemaker`，其它值拒绝启动 |
| LOCALE | 主 App 界面语言（BCP 47），只用于宿主提示弹窗与菜单文案（中 / 日 / 英） |
| minSdk / versionCode / versionName | 30 / 1 / `0.1.0` |
| Release 资产名 | `Tyranor-Next-LiveMaker.apk`（标签 `v<版本>`） |

- 只有协议版本、`ENGINE`、`GAME_DIR` 与目录校验不符才拒绝启动；`SETTINGS_JSON` 坏 JSON、深嵌套、字段类型不对，以及 `GAME_ID` / `GAME_NAME` / `LOCALE` 缺失或非法，只记日志并按空值/默认处理。
- `SETTINGS_JSON` 缺省字段沿用宿主/剧本默认；整数超出 `0..100` 夹到范围内，类型错误或未知字段忽略并记日志。
- `GAME_KEY = lowercase_hex(SHA-256("livemaker\0" + canonicalPath)[0..12])`（24 字符）。
- 宿主从游戏目录自动发现封包（`game.dat`、`<stem>.ext`+`<stem>.dat`、独立 `.dat`、尾部附加 VF 的 `.exe` 或散文件 `live.lpb`），不要求手动改名或放置 `livemaker.runtime` 标记文件。
- 存档、原作 0..999 槽位与 `save:` 缩略图只写 `filesDir/games/<GAME_KEY>/userdata/`；**不得写游戏目录**，游戏目录一律只读（原版 `save.dat` 仅支持只读导入）。
- 详细协议与设置映射见 `docs/tyn-integration.md`。以主 App 的《LiveMaker 宿主启动协议》为上游约定，改动协议时同步本文档与 `docs/tyn-integration.md`。

## 禁止入库

- 商业游戏资源与数据：商业作品的 `.dat` / `.ext` / `.exe` / `.gal` / `.lsb` / `save.dat`、音频、视频、存档和游戏截图（仓库自带的原创合成样例 `demo/game.dat` 除外）。
- 密钥材料：签名私钥、keystore、口令、token、`local.properties` 中的凭据。
- 本机绝对路径（含盘符的 Windows 路径、用户主目录路径）、用户名、设备序列号等个人标识；文档只写仓库相对路径。
- 构建产物：`target/`、`build/`、`android/.gradle/`、`android/**/build/`、`android/app/src/main/jniLibs/`、`*.apk`、`*.aab`、日志。
- 提交前自查 `git status` 与 `git diff`，确认没有上述内容。

## 禁止的自动化动作

- 只有用户明确授权时才可创建 Release、打 tag 和发布产物。正式发布从 `main` 手动运行 `Build and test`，传入 `release_tag`。
- 不修改仓库可见性（public/private）或任何仓库设置。
- 正式签名只在 GitHub Actions 的发版作业中执行。本机调试只用 debug 签名，且产物不得分发。

## 资源与串行约束

- `cargo` 构建、Gradle 构建、模拟器/设备部署**必须串行**，不得并行运行。
- 内存预算按 **16 GB** 规划，编译线程数与 Gradle worker 保持受控（如 `-j 2`、`--max-workers=2`）。
- 只读子代理（文档、审查、取证）不跑编译、不启模拟器。

## 改动纪律

- 只改与任务相关的文件；不为顺手重构扩大 diff。
- Android 宿主新增代码放在 `android/` 与 `src/android.rs`（`cfg(target_os = "android")`），桌面 CLI 行为保持不变。
- 提交说明用中文（类型前缀小写英文，如 `feat(android): ...`），写清「做了什么 / 没做什么 / 验证到哪一步」。不提交即不声称完成。
