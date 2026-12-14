# 变更记录

## 0.1.0（versionCode 1）

首个独立外置宿主版本：将 `olivemaker3`（Rust 内核 `0.9.1`）参照 `Tyranor-Next-Minori` 重构为 Tyranor Next 专属 LiveMaker 2/3 外置宿主 APK（`com.tyranor.next.livemaker`，无桌面图标，只接受 TYN 显式启动，游戏目录严格只读）。

### 宿主与协议接入

- 包名迁移为 `com.tyranor.next.livemaker`，唯一导出入口 `.LiveMakerLaunchActivity`（Action `com.tyranor.next.livemaker.action.RUN`），游戏主界面 `.LiveMakerActivity` 运行于独立进程 `:game`。
- 实现 TYN 标准启动协议 v1（`com.tyranor.next.extra.PROTOCOL_VERSION` / `ENGINE` / `GAME_ID` / `GAME_NAME` / `GAME_DIR` / `SETTINGS_JSON` / `LOCALE`），支持 `LiveMakerRunningGame` 进程重入复用与参数变更重启。
- 接入 `SETTINGS_JSON` 五项设置：`textSpeed`（对白逐字速度，100 立即显示）、`bgmVolume`、`seVolume`、`screenEffects`（粒子/火焰/波纹/转场特效开关）与 `menuButton`（右上角悬浮菜单按钮显示开关，隐藏后仍可用返回键呼出）。
- 实现宿主私有存档隔离：`filesDir/games/<GAME_KEY>/userdata/`（`GAME_KEY = hex(SHA-256("livemaker\0" + canonicalPath)[0..12])`），统一承载 3 槽模块快照存档（v4）、原作 0..999 槽位与 `save:` PNG 缩略图；游戏目录严格只读，原版 Windows `save.dat` 仍可只读导入。
- 补齐宿主三语（中 / 日 / 英）本地化弹窗与菜单、JNI 边界 `catch_unwind` 与异常检查、JSON 解析递归深度限制、权限弹窗取消处理与退出刷盘。

### 封包发现与内核兼容

- 自动发现只读游戏目录中的 `game.dat`、`<stem>.ext`+`<stem>.dat`、独立 `.dat`（排除 `save.dat`）、尾部附加 VF 的 `.exe` 及根目录散文件 `live.lpb`，不再需要手动改名或放置 `livemaker.runtime` 标记文件。
- 集成 `olivemaker3` 0.9.1 与 pylivemaker 对齐特性：VF 100..102 / 分卷 / 64-bit 偏移 / LiveMaker Pro TScramble 加密、LPB 103..117、LSB 103..117、TpWord v099..v105 富文本与打字机、GAL Gale100..107 & GaleX200、LPM 菜单、LiveCinema 106..113、Flip 几何/遮罩转场、Movie 视频叠加、Particle/Fire/MapImg/Wave 特效、数据库游标 API 与 v4 VM 状态快照。

### 构建与验证

- 新增 Gradle 工程（`android/`）、`tools/build-android.ps1`、`docs/tyn-integration.md`、JVM 协议契约测试 `LiveMakerLaunchRequestTest` 以及 GitHub Actions 双 ABI CI 与发版流水线（`.github/workflows/build.yml`）。
- 已验证：桌面 `cargo test --locked -j 2` 共 153 项通过、`LiveMakerLaunchRequestTest` 通过、`tools/build-android.ps1 -Release` 构建 `arm64-v8a` Debug/Release APK 与 `lintVitalRelease` 通过。

### 已知限制与未验证

- 经新版 TYN 扫描并端到端拉起 `com.tyranor.next.livemaker` 的真机/模拟器游玩、`x86_64` 模拟器实测仍待验收。
- Android 系统 `MediaPlayer` 不支持的私有/老旧视频编解码（如 WMV3）会自动平滑跳过一次性片头；不支持写回 Windows 原版 `save.dat`。
