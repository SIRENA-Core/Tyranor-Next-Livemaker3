# Tyranor Next 集成说明

LiveMaker 外置宿主（`olivemaker3`）参照 `Tyranor-Next-Minori` 设计，与 Tyranor Next（下称 TYN）之间仅通过显式 Intent 与共享存储路径通信。上游协议见 TYN 仓库的《LiveMaker 宿主启动协议》（`docs/LiveMaker宿主启动协议.md`）。

## 组件与版本

| 项目 | 值 |
| --- | --- |
| 包名 | `com.tyranor.next.livemaker` |
| 唯一 exported 入口 | `com.tyranor.next.livemaker.LiveMakerLaunchActivity` |
| 运行 Activity | `com.tyranor.next.livemaker.LiveMakerActivity`（`exported=false`，`process=":game"`） |
| Action | `com.tyranor.next.livemaker.action.RUN` |
| minSdk / ABI | 30 / `arm64-v8a`、`x86_64` |
| versionCode / versionName | 1 / `0.1.0` |
| 启动协议 `PROTOCOL_VERSION` | 1 |
| Release | 标签 `v<版本>`，资产名固定 `Tyranor-Next-LiveMaker.apk` |

不声明 `MAIN` / `LAUNCHER` 桌面入口。TYN 通过显式组件拉起，宿主自行请求“所有文件访问权限”。

## 标准协议（`PROTOCOL_VERSION = 1`）

前缀统一为 `com.tyranor.next.extra.`。除 `PROTOCOL_VERSION` 为 `int` 外其余均为 `String`。

| 名称 | 宿主行为 |
| --- | --- |
| `PROTOCOL_VERSION` | 只接受 `1`；大于 `1` 提示更新宿主；缺失、非整数或小于 `1` 拒绝启动 |
| `ENGINE` | 必须为 `livemaker` |
| `GAME_DIR` | 游戏目录规范化绝对路径；缺失或空串拒绝启动 |
| `GAME_ID` | 只记录哈希日志，不参与识别和存档路径派生 |
| `GAME_NAME` | 显示名；超过 200 字符忽略并记日志 |
| `SETTINGS_JSON` | 见下节；缺失、空串或非法 JSON 按空对象处理 |
| `LOCALE` | 主 App 界面语言（BCP 47），仅用于宿主弹窗与菜单文案（支持中/日/英） |

## `SETTINGS_JSON`

所有字段缺省均表示使用宿主默认行为：

| 字段 | 类型与取值 | 说明 |
| --- | --- | --- |
| `textSpeed` | `int` `0..100` | 对白逐字速度，越大越快，`100` 为立即显示；缺省按剧本原速 |
| `bgmVolume` | `int` `0..100` | 循环音乐（BGM）音量倍率，缺省 `100` |
| `seVolume` | `int` `0..100` | 单次音效/语音（SE）音量倍率，缺省 `100` |
| `screenEffects` | `boolean` | 粒子/火焰/波纹/转场画面效果开关，缺省 `true` |
| `menuButton` | `boolean` | 右上角悬浮菜单按钮显示开关，缺省 `true`（隐藏后仍可用返回键呼出菜单） |

整数超出 `0..100` 夹到范围内；类型错误或未知字段忽略并记日志。

## 档案发现与存档隔离

- 宿主直接从只读游戏目录发现 LiveMaker 封包，按以下顺序探测（无需再手动改名或放置 `livemaker.runtime`）：
  1. `game.dat`（忽略大小写）
  2. `<stem>.ext` + `<stem>.dat` 索引配对（排除 `save.ext`）
  3. 其余含 `live.lpb` 的 `.dat`（排除 `save.dat`）
  4. 尾部附加 VF 封包的 `.exe`（`MZ` 头 + 末尾 `[u32 offset]["lv"]` + `vf` 头 + `live.lpb`）
  5. 散文件工程目录（根目录直接存在有效 `live.lpb`）
- 游戏目录严格只读。存档、原作 0..999 槽位及 `save:` 缩略图统一写入宿主私有目录：
  - `GAME_KEY = lowercase_hex(SHA-256("livemaker\0" + canonicalPath)[0..12])`
  - 目录：`filesDir/games/<GAME_KEY>/userdata/`（含 `slot-1..3.json`、`native/slot-<N>.json`、`native-assets/`）
- 原版 Windows `save.dat` 仍支持从游戏目录只读导入。

## 后台重入处理

宿主记录最近一次启动的 `(gameDir, settingsJson)` 指纹：
- `:game` 进程存活且指纹一致：直接把原游戏任务带回前台，保留未存档进度；
- `:game` 进程存活且指纹变化：结束 `:game` 进程并在退出后按新参数重启；
- `:game` 进程已退出：清理残留任务记录并冷启动。

## 本地构建与测试

```powershell
# Rust 单元测试与 Android JNI 编译检查
cargo test --locked -j 2
cargo check --locked --lib --target aarch64-linux-android -j 2

# Java 协议契约测试（纯 JVM）
javac -encoding UTF-8 -d target/host-tests -sourcepath android/app/src/main/java android/tests/LiveMakerLaunchRequestTest.java
java -cp target/host-tests com.tyranor.next.livemaker.LiveMakerLaunchRequestTest

# 构建原生库与 APK
./tools/build-android.ps1 -Release
```
