# 转换图片

本指南说明如何用 `image-convert` 批量转换图片格式。

## 准备

`image-convert` 为纯 Rust 实现，不需要外部二进制。用 `cargo build --release` 构建即可。下文命令假定 `image-convert` 可执行文件在 `PATH` 中。

## 转换整个目录

把目录中的图片转换为 WebP：

```bash
image-convert -i D:\images -f webp
```

目标格式由 `-f` 指定。`-i` 可以重复，目录会按图片扩展名递归收集。默认就地转换，输出写到源文件所在目录。

完整命令格式：

```bash
image-convert -i <输入路径...> -f <目标格式> [选项]
```

## 常用操作

### 指定输出目录并控制并发与质量

把 `D:\images` 下的图片递归两层转为 JPEG，写到 `D:\out`，并发 8，质量 75：

```bash
image-convert -i D:\images -f jpg -o D:\out -d 2 -j 8 -q 75
```

### 先预览再写盘

只列出将转换的文件，不写盘：

```bash
image-convert -i D:\images -f png --dry-run
```

### 覆盖已有输出并优化 PNG

覆盖已存在的输出，并对 PNG 启用最高无损压缩：

```bash
image-convert -i D:\images -f png --overwrite --optimize
```

### 查看格式能力与元数据摘要

打印各目标格式对 `-q` 与元数据的支持情况：

```bash
image-convert --list-formats
```

只列出图片的元数据摘要，不转换：

```bash
image-convert -i D:\images --meta list
```

这两条命令只读取信息，不需要 `-f`。其他场景必须显式给出目标格式。

## 下一步

全部参数、输出规则与已知限制见 [image-convert 参考](../reference/image-convert.md)。
