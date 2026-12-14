# Tyranor-Next-Livemaker3

为 [`Tyranor-Next`](https://github.com/SIRENA-Core/Tyranor-Next)（下称 TYN）提供 **LiveMaker 2/3** 引擎（VF 封包 / 散文件工程）的 Android 外置宿主 APK。引擎采用 Rust 实现，源自 [`SIRENA-Core/olivemaker3`](https://github.com/SIRENA-Core/olivemaker3)（内核版本 `0.9.1`）。

当前宿主版本为 `0.1.0`（`versionCode 1`，最低 Android 11 / API 30，支持 `arm64-v8a` 与 `x86_64`）。

## 仓库结构

```text
Tyranor-Next-Livemaker3/
├── src/                # Rust 核心引擎（VF 封包、GAL/X200、LPM、LiveCinema、LSB VM、数据库、快照与 Android JNI 桥）
├── tests/              # 桌面回归、玩法矩阵与 pylivemaker 对齐测试
├── android/            # Java 宿主层（com.tyranor.next.livemaker）、Gradle 工程与 JVM 协议契约测试
├── demo/               # 原创短篇测试样例 Tidal Signals（game.dat 与生成校验脚本）
├── tools/              # Android 原生与 APK 构建脚本、样例打包脚本
├── docs/               # TYN 集成说明与历史作品兼容验收记录
├── .github/workflows/  # 桌面测试、双 ABI Android 构建与签名发版流水线
└── AGENTS.md / CHANGELOG.md
```

## 与 Tyranor Next 的启动契约

宿主没有桌面图标，只接受 TYN 的显式组件拉起。游戏目录保持**严格只读**，不再需要手动改名 `game.dat` 或放置 `livemaker.runtime` 标记文件。

| 字段 | 约定值 / 说明 |
| :--- | :--- |
| 包名 | `com.tyranor.next.livemaker` |
| 启动 Activity（`exported=true`） | `com.tyranor.next.livemaker.LiveMakerLaunchActivity` |
| 运行 Activity（`exported=false`） | `com.tyranor.next.livemaker.LiveMakerActivity`（`process=":game"`） |
| Intent Action | `com.tyranor.next.livemaker.action.RUN` |
| `com.tyranor.next.extra.PROTOCOL_VERSION` | `int`，当前为 `1` |
| `com.tyranor.next.extra.ENGINE` | `string`，固定 `livemaker` |
| `com.tyranor.next.extra.GAME_ID` | `string`，游戏库条目标识，仅用于日志 |
| `com.tyranor.next.extra.GAME_NAME` | `string`，显示名（最长 200 字符） |
| `com.tyranor.next.extra.GAME_DIR` | `string`，游戏目录规范化绝对路径 |
| `com.tyranor.next.extra.SETTINGS_JSON` | `string`，见下表 |
| `com.tyranor.next.extra.LOCALE` | `string`，主 App 界面语言（BCP 47），控制宿主弹窗与菜单文案（中 / 日 / 英） |

完整协议、封包自动发现顺序、进程重入逻辑与手动 `adb` 调试说明见 [TYN 集成说明](docs/tyn-integration.md)。

### 下发设置项（`SETTINGS_JSON`）

所有字段缺省均表示沿用宿主与剧本默认行为；整数超出 `0..100` 夹到范围内，类型错误或未知字段忽略并记日志。

| JSON 键 | 类型与取值 | 说明 |
| :--- | :--- | :--- |
| `textSpeed` | 整数 `0..100` | 对白逐字速度，越大越快，`100` 为立即显示 |
| `bgmVolume` | 整数 `0..100` | 循环音乐（BGM）主音量倍率 |
| `seVolume` | 整数 `0..100` | 单次音效/语音（SE）主音量倍率 |
| `screenEffects` | `boolean` | 粒子 / 火焰 / 波纹 / 转场画面特效开关 |
| `menuButton` | `boolean` | 右上角悬浮菜单按钮显示开关（隐藏后仍可用系统返回键呼出菜单） |

## 封包发现、音频与存档隔离

- **自动发现封包**：按 `game.dat` → `<stem>.ext`+`<stem>.dat`（排除 `save.ext`）→ 其余含 `live.lpb` 的 `.dat`（排除 `save.dat`）→ 尾部附加 VF 的 `.exe`（`MZ` + `[u32 offset]["lv"]`）→ 根目录散文件 `live.lpb` 顺序自动探测。
- **私有存档隔离**：模块 3 槽存档（`slot-1..3.json`，v4 VM 状态快照格式，向下兼容 v1–v3）、原作 0..999 槽位（`native/slot-<N>.json`）及 `save:` PNG 缩略图（`native-assets/`）统一保存在宿主私有目录 `filesDir/games/<GAME_KEY>/userdata/`（`GAME_KEY = hex(SHA-256("livemaker\0" + canonicalPath)[0..12])`）。
- **原生存档导入**：支持从只读游戏目录直接导入 Windows 原版 `save.dat`（`GAMESAVEDATA` v200–v202），导入后可继续推进并通过快照存档持久化。

## 兼容范围与已验证样本

### 当前兼容范围

- **封包与工程**：单文件 VF（v100..102）、外置 `.ext`+`.dat`、`.001`..`.099` 分卷与 >4 GiB 64-bit 偏移、尾部附加 VF 的 `.exe`、散文件 `live.lpb` 目录及 LiveMaker Pro 加密成员（TScramble + zlib）；支持 LPB 103..117、LSB 103..117，工程元数据 CP932 失败时回退 GBK。
- **图像与演出**：GAL（Gale100–107 与 GaleX200，含 JPEG+zlib Alpha、4/8/16/32bpp、乱序分块反混洗、多帧与 `PR_INDEX` 选帧）、二进制与 XML LPM 图像菜单、LiveCinema 106–113 时间轴、`PropertyMotion` 缓动、`Flip` 几何/灰度遮罩转场、`Movie` 视频叠加、`ParticleNew`/`FireNew`/`MapImgNew`/`WaveNew` 特效。
- **文本、交互与数据**：TpWord v099–v105 富文本（Decorator、Ruby 注音、内联图、可点击链接与逐字打字机）、对话历史与已读追踪（`CallHist`/`ClearHistory`/`FormatHistory`/`ClrRead`）、外部 TTF/OTF 字体与 PUA 字形加载、滑条/量表/滚动条/文本输入框、数据库直访与游标 API、多维数组与无步数上限单步推进。
- **明确不支持**：Android 系统 `MediaPlayer` 不支持的私有/老旧视频编解码（如 WMV3，遇到一次性片头自动平滑跳过）；写回 Windows 原版 `save.dat`。

### 历史作品兼容记录

> 以下真实作品记录产自外置宿主迁移前的 `0.9.1` 内核 / 旧模块验证阶段；迁移为 `com.tyranor.next.livemaker` 外置宿主后的经 TYN 端到端扫描与真机/模拟器游玩验收仍待补齐。

| 作品 | 形态 | 历史验证记录 |
| --- | --- | --- |
| **Tidal Signals**（原创样例） | 单文件 `demo/game.dat` | 双结局、存读档与桌面校验，见 [demo/README.md](demo/README.md) |
| **GTE・SP**（官方样例） | `game.ext` + `game.dat` | 学校与商店街路线、地点地图，见 [docs/GTE-SP.md](docs/GTE-SP.md) |
| **彼のおもいで** Ver.1.01 | 尾部附加 VF `.exe` | 标题、对白、音频与通关流程，见 [docs/KARE-NO-OMOIDE.md](docs/KARE-NO-OMOIDE.md) |
| **タマシイ横丁** Ver.1.02 | 尾部附加 VF `.exe` | 双结局与探索热点交互，见 [docs/TAMASHII-YOKOCHOU.md](docs/TAMASHII-YOKOCHOU.md) |
| **献给精灵神的祭品巫女** | LiveMaker Pro 加密封包 | 标题、地图、战斗、商店、数据库与原生存档导入，见 [docs/PRINCESS-SACRIFICE.md](docs/PRINCESS-SACRIFICE.md) |
| **死月妖花～四月八日～** Ver1.16.19.17 | 942 MB 尾部附加 VF `.exe` | 片头、注意事项、标题、章节地图、第一章对白与自动存档，见 [docs/SHIGETSU-YOUKA.md](docs/SHIGETSU-YOUKA.md) |

## 本地构建与验证

桌面验证需要 Rust / Cargo；Android 宿主构建需要 JDK 17、Android SDK Platform 36、Build Tools 36.1.0、Android NDK 与 Rust `aarch64-linux-android`（以及可选 `x86_64-linux-android`）目标。

```powershell
# Rust 单元测试与样例求值
cargo test --locked -j 2
cargo run --locked -- list demo
cargo run --locked -- eval demo

# Java 启动协议与设置解析契约测试（纯 JVM）
javac -encoding UTF-8 -d target/host-tests -sourcepath android/app/src/main/java android/tests/LiveMakerLaunchRequestTest.java
java -cp target/host-tests com.tyranor.next.livemaker.LiveMakerLaunchRequestTest

# 构建原生库与 Debug / Release APK（加 -AllAbis 强制校验双 ABI）
./tools/build-android.ps1 -Release
```

正式签名与发版在 GitHub Actions（`.github/workflows/build.yml`）中通过手动触发 `workflow_dispatch` 并传入 `release_tag`（如 `v0.1.0`）执行，自动校验 `CHANGELOG.md` 对应章节并输出 `Tyranor-Next-LiveMaker.apk` 与 `SHA256SUMS.txt`。试用说明见 [android/TRIAL.md](android/TRIAL.md)。
