# Tidal Signals

原创 LiveMaker 3 测试剧本。`game.dat` 包含 VF v102 目录、LPB 项目设置、三份 LSB v117 脚本和 640×480 的港口背景。对白使用 TpWord v105。剧本引擎通过选择值执行条件跳转。

将 `game.dat` 放在单独的游戏目录中即可被 Tyranor Next 自动识别为 LiveMaker（不再需要 `livemaker.runtime` 标记文件）。进入游戏后点击开场对白继续，然后选择 **Follow the lighthouse** 或 **Wait on the pier**。两条路线各有一页结局。

## 重新生成和校验

`generate.py` 生成全部剧情、图像和封包。生成和校验使用 pylivemaker `ceeb12911c571fe6da77107bb0eaf7eb29594612` 和 Pillow。安装依赖需要 Python 3 和 Git。以下命令从仓库根目录执行，先校验随源码提供的封包，再把重新生成的样例写入 `build/demo/`。

```sh
python3 -m venv build/demo-venv
build/demo-venv/bin/python -m pip install Pillow 'pylivemaker @ git+https://github.com/pmrowla/pylivemaker.git@ceeb12911c571fe6da77107bb0eaf7eb29594612'
build/demo-venv/bin/python -B demo/verify.py
build/demo-venv/bin/python -B demo/generate.py --output build/demo
build/demo-venv/bin/python -B demo/verify.py build/demo/game.dat
```

校验读取 VF 条目和校验和，检查所有 LSB 往返序列化后的字节，解码 PNG，并从 LSB 解析开场对白、菜单文本、条件跳转和每条路线的结局。 [原版播放器验证](WINDOWS-VERIFICATION.md)
