# Livemaker3-Tyn 0.9.1 玩家外测

本版修复了部分机器上的构建与存档恢复问题，并改善了过场淡入淡出、多帧图片、界面组件和未知指令的容错。遇到无法识别的演出时会跳过并记录警告，而不再中断整个场景。

这是 Tyranor Next 的独立 Android 引擎模块，支持 Android 8 及以上的 64 位 ARM 手机和平板。模块在本地读取 LiveMaker 3 游戏。以下步骤适用于收到外测 APK 和样例 ZIP 的玩家。源码构建与样例文件见[项目说明](../README.md)。

## 安装与试玩

1. 安装 [Tyranor Next 1.72](https://github.com/Weiss-UltimateSavior/Tyranor-Next/releases/tag/beta-1.72) 和包中的 `LiveMakerRuntime-0.9.1.apk`。装过 0.5.0 等旧调试版的玩家，请先备份游戏目录中的 `livemaker-saves`，卸载旧模块后再安装。两者使用不同签名。
2. 解压包中的 `TidalSignals.zip`，例如得到 `Games/Tidal Signals/game.dat` 和 `Games/Tidal Signals/livemaker.runtime`。
3. 在 Tyranor Next 的「工具 → 引擎模块管理」启用 Livemaker3-Tyn，将 `Games` 添加为扫描目录并重新扫描。从游戏库打开该游戏，再按提示授予模块存储权限。
4. 轻触画面推进对白，直接点选想走的路线。用右上角菜单或系统返回键打开「对话历史」「存档」「读档」「导入原生存档」「退出游戏」。三个存档槽保存在各游戏自己的目录里。

## 想帮忙测的话

先试一下对话框里的文字能否看清，选项图的位置是否点得准。可以在选项前存档，退出游戏后重新从 Tyranor 启动，经游戏菜单读回该存档，再选另一条路线。

《タマシイ横丁》Ver.1.02 可从 [作者发布页](https://www.freem.ne.jp/win/game/18882) 下载。将解压出来的游戏主 EXE 原样复制为新游戏目录中的 `game.dat`，再从原创样例复制 `livemaker.runtime`。已有游戏目录和存档可直接使用。

反馈时请附手机或平板型号、Android 版本、游戏名称及版本、横竖屏方向，以及出问题前的最后一步操作。涉及排版或触摸时，附一张完整游戏画面截图，便于复核。

本次外测重点是画面、触控、读档和文本输入。Windows 专用字体在 Android 上可能以近似字体显示，部分逐字文字装饰和转场动画仍有差异。
