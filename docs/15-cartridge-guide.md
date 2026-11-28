# 编写并分享 QianLab 卡带

在 Playground 的源代码区粘贴下面的程序。点击「运行」，用左右方向键移动黄色像素。可以暂停后点击「下一帧」，检查一次输入怎样改变画面。

```qian
let x = 15;
while true {
  let mask = buttons();
  let left = mask / 4;
  let right = mask / 8;
  x = max(0, min(31, x + (right - (right / 2) * 2)
                       - (left - (left / 2) * 2)));
  screen(1);
  pixel(x, 10, 14);
  present();
}
```

`buttons()` 返回本帧的按键掩码。Qian 的整数除法可以取出对应位，例如左键所在的位除以 4 后成为最低位。`screen(1)` 将画面填成深蓝色，`pixel(x, 10, 14)` 在第 10 行绘制黄色像素。循环在 `present()` 时把本帧提交给宿主。 [像素屏、按键和调色板](../spec/console.md)

你可以先改变 `x` 的初值、行号和颜色。加入第二个跟随位置的像素，再用 `frame()` 做闪烁。《灯径》在这几个接口上实现了墙体、收集物、出口和重开。 [《灯径》源码](../examples/lantern.qian)

## 分享

1. 在 Playground 点击「下载 .qian」，保存源码。
2. 在独立播放器导入该文件，确认可以运行。点击「下载卡带」可把源码、标题和格式版本打包成 `.qcart`。
3. 将文件交给试玩者。他们在独立播放器点击「载入游戏」即可运行，首次缓存完成后也可以离线载入。 [播放器构建和试玩入口](../README.md#分发独立播放器)

## 在 QEMU 试玩

从仓库根目录执行。替换 `my-game.qian` 为你的文件路径。

```sh
python os/build.py run --cartridge my-game.qian
```

也可以先用 `qian compile` 生成 `.qbc`，再把同一份字节码交给独立播放器和 QEMU。 [QEMU 依赖与操作](../os/README.md) · [CLI 回放契约](../spec/cli.md#卡带回放)
