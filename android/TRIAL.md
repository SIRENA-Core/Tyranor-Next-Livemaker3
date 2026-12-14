# Tyranor Next LiveMaker 外置宿主试玩说明

本模块已按 `Tyranor-Next-Minori` 架构升级为 Tyranor Next 的独立外置宿主 APK（包名 `com.tyranor.next.livemaker`，协议版本 `1`，支持 Android 11+ 的 `arm64-v8a` 与 `x86_64` 设备）。详细启动协议、设置项与构建步骤见 [TYN 集成说明](../docs/tyn-integration.md) 与 [项目说明](../README.md)。

## 安装与试玩

1. 安装新版 Tyranor Next 与外置宿主 `Tyranor-Next-LiveMaker.apk`（从 Tyranor Next 引擎页 LiveMaker 卡片下载，或通过 `tools/build-android.ps1` 本地构建调试包）。
2. 将游戏目录直接放到手机可共享存储目录下（如 `Games/<游戏名>/`），**不再需要把 EXE 改名为 `game.dat` 或放置 `livemaker.runtime` 标记文件**。
3. 在 Tyranor Next 中添加父目录 `Games` 并扫描，系统会按 VF 封包结构自动识别为 **LiveMaker**；启动前可在「引擎 → LiveMaker」或单游戏设置中调整文字速度、BGM/音效音量、画面与转场效果以及右上角悬浮菜单按钮。
4. 从游戏库启动游戏，首次打开时按提示授予宿主“所有文件访问权限”。轻触画面推进对白，直接点选选项或热点；用右上角悬浮菜单按钮或系统返回键调出「对话历史」「存档」「读档」「导入原生存档」「退出到 TYN」。

## 存档与目录规则

- 游戏目录保持严格只读，不会在游戏目录内生成 `livemaker-saves/`。
- 模块 3 槽存档、原作 0..999 槽位及 `save:` 缩略图隔离保存在宿主私有目录 `filesDir/games/<GAME_KEY>/userdata/`。
- 仍可在游戏菜单中通过「导入原生存档」从游戏目录只读导入 Windows 原版 `save.dat` 并继续游玩和存档。

## 反馈建议

反馈问题时请附设备型号、Android 版本、游戏名称与版本、横竖屏方向，以及出问题前的最后一步操作和完整画面截图。
