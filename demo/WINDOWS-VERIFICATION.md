# 原版 LivePlayer 验证

使用 LiveMaker 3 `03.17.12.28` 安装包中的原版 `LivePlayer.exe` 和 `Live.dll`。在独立的 Wine 前缀中通过 Wine `11.22` 和 Xvfb 运行。给播放器传入 `.` 作为游戏目录，从该目录加载测试封包。[LiveMaker 官方下载](https://livemaker.net/)

实测 `game.dat` SHA-256 为 `a842c86b3d8f7b557d69df27d2913cd0b3b8a08aa0882f7133944cc4baca937e`。新建目录中只放该封包，原版播放器打开标题为 **Tidal Signals** 的窗口，客户区为 640×480。Wine 文件跟踪记录了对 `game.dat` 的读取，其中分别读取了与 `live.lpb` 和 `gamemain.lsb` 条目相符的压缩数据长度 327 和 964 字节。

直接截取玩家窗口和使用 Wine 虚拟桌面时，游戏显示区都持续黑屏。单独的矩形绘制控制样本也出现黑屏。原版播放器的背景、对白显示和点击选择流程仍待验证。

独立校验脚本通过 pylivemaker 检查封包校验和、LSB 的往返序列化、菜单及两条条件跳转。通过 Pillow 验证背景图像。使用相同依赖重新生成后，封包与实测版本逐字节一致。[生成及校验命令](README.md)
