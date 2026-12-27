# forge 性能与可靠性指南

本文只描述当前代码中可验证的机制，不给出与硬件、字体、显示服务器无关的固定性能数字。

## 当前机制

### PTY 输出合并

Block reader 使用容量为 8 的有界队列传递最多 32KiB 的输出块，GTK 每次事件回调只处理一块；当 UI 落后时，reader 和内核 PTY 缓冲区会自然施加背压。首次 eventfd 唤醒立即分发，持续积压的后续块按 8ms 间隔调度，避免输出源反复立即就绪而长期占用 GTK 主循环。

### Block 输出上限

Block 模式提供以下实际生效的配置：

```toml
max_visible_blocks = 200
lazy_load_threshold = 1000
truncation_threshold_lines = 50000
max_collapsed_output_lines = 25
virtual_scroll_margin = 1
```

- `max_visible_blocks` 限制内存中的近期块数量。
- `lazy_load_threshold` 限制从持久化历史恢复的近期记录。
- `truncation_threshold_lines` 限制极大输出的展示高度。
- `max_collapsed_output_lines` 控制折叠摘要。
- `virtual_scroll_margin` 控制视口外预留范围。

历史载入和撤销会复用卡片构造时计算的高度，避免为同一条输出重复处理 ANSI 转义和 Unicode
宽度。恢复时先插入占位卡片，再按可见范围和预留范围显示内容。被筛掉的卡片不占滚动高度。
磁盘读取完成后，工作线程立即通知 GTK 主线程载入记录。首次折叠或筛选需要预览时才生成折叠摘要，
避免为展开的卡片预先扫描输出末尾。卡片上的固定提示按需显示，减少创建控件时向 X11 查询指针位置的次数。
无障碍描述在创建时即可读取。
批量删除将记录移入撤销槽，避免复制命令和输出。撤销时一次合并多个区间，避免逐张扫描历史。

当前“虚拟滚动”主要隐藏视口外 widget，并未把每个 Block 的 VTE renderer 真正销毁或循环复用。因此大量长输出仍可能占用显著内存；不要把这些选项视为严格的内存配额。

### 历史写入

保存 Block 历史时会展开路径开头的 `~/` 并创建父目录。后台写入线程先检查命令、输出等字段能否被读回。
编码后的记录连同长度前缀不超过 64 KiB 时，直接在内存中暂存。超过后，写入线程改用同目录的匿名文件。
它从最新记录开始计算压缩前后的总大小，一次复制符合两项上限的连续记录，保留原来的顺序。

两种路径都会在目标目录创建临时文件，写入并同步后再原子替换。字段超限或暂存内容不完整时，
写入会在替换前停止，保留上次成功保存的历史。

可选 zstd 压缩：

```toml
block_history_path = "~/.local/share/forge/block-history.bin"
block_history_compress = true
```

独立的命令面板历史是轻量 JSONL 索引，只保存 command、cwd、exit code 和完成时间：单条最多 1 MiB、文件超过 32 MiB 会触发压缩，并按 `command_history_max_entries` 保留近期记录。它不复制 Block 输出，因此即使关闭全量 Block 历史也能提供 `@` 搜索。

### Notebook 输出

每个 Notebook cell 的 stdout/stderr 合计最多保留 256 KiB。输出在 worker 中读取并定期送回 GTK；Stop/Stop All 使用进程组取消，避免只终止外层 shell 而留下孙进程。Notebook 不是无限日志查看器，长输出应重定向到文件。

### Git 状态探测

Git 分支、dirty、ahead/behind 通过单个 `git status --porcelain=v2 --branch` 获取。进程级 worker 会合并同一路径的并发请求并缓存最近结果；GTK 主线程最多等待 12ms，慢查询继续在后台执行。Git 子进程仍有 500ms 硬超时，超时会 kill 并 wait，避免僵尸进程。

### Release 配置

`Cargo.toml` 的 release profile 已启用：

```toml
[profile.release]
lto = "thin"
codegen-units = 1
strip = "symbols"
```

这在保留 panic unwind 的同时减少最终二进制体积，并允许跨 crate 优化。

## 可复现测量

先固定 Rust 工具链、GTK/VTE 版本、字体、显示服务器和窗口大小。然后记录：

```bash
cargo build --release --locked
./scripts/benchmark.sh
```

脚本报告二进制大小、headless CLI 启动耗时、测试耗时和直接依赖数。GUI 冷启动、渲染吞吐和 RSS 应在相同的 Xvfb/Xephyr 或 Wayland compositor 环境单独测量，不能用 `timeout GUI --help` 代替。

### 测量 Find 的跳转和绘制

在 Linux 开发环境中安装 `xvfb`、`xauth` 和 `dbus-run-session` 后运行
`make benchmark-search`。使用 Nix 时可运行 `nix develop --command make benchmark-search`。
每次测量在独立进程中使用 X11、Cairo 和 800×480 的 GTK 窗口，关闭滚动动画。
测试文档包含 10,000 行中英文混排文本，每行有一处匹配。完成索引和高亮后，
在文档首尾之间来回跳转。先预热 6 次，再测量 40 次。

`target/find-navigation.json` 包含原始样本、GTK 版本和以下指标。

| 指标 | 含义 |
| --- | --- |
| `selection_p95_us` | 选中匹配项并请求滚动的同步耗时，第 95 百分位，单位为微秒 |
| `after_paint_p95_us` | 从发起跳转到选区进入可见区域并收到 GTK 的 after-paint 信号，单位为微秒 |
| `peak_rss_kib` | 该测试进程整个生命周期的峰值常驻内存，取自 Linux 的 VmHWM |

默认上限为 100,000 微秒和 262,144 KiB。任一指标超限会先写出报告，再返回失败。
同一台机器上多次测量后，可用 `FORGE_FIND_P95_US=50000 FORGE_FIND_RSS_KIB=196608 make benchmark-search`
调整上限。比较时保持硬件、工具链、编译参数、GTK 和字体一致。
测量范围仅覆盖已建立索引的 GTK 文本文档，不包含初次扫描、实时终端、合成器呈现或物理显示延迟。

### 测量 Quick Select 筛选和重绘

运行 `make benchmark-quick-select`。使用 Nix 时运行
`nix develop .#vte-oracle --command make benchmark-quick-select`。
测试在独立的 Xvfb 进程中打开 Quick Select，使用 64 条屏幕网址和 64 条历史路径。
在主机、目录、行列号和来源条件之间循环切换，预热 8 次后记录 40 次。
每次绘制后检查匹配行、选中项和可见范围，关闭后确认焦点返回原控件。

`target/quick-select.json` 中的 `filter_p95_us` 记录同步更新耗时，
`after_paint_p95_us` 包括到 GTK 下一帧绘制完成的时间。两者均为微秒。
默认绘制耗时上限为 100,000 微秒，进程峰值 RSS 上限为 262,144 KiB，
可通过 `FORGE_PICKER_P95_US` 和 `FORGE_PICKER_RSS_KIB` 调整。报告保留原始样本。
计时从修改筛选框开始，不包括扫描终端、打开和关闭窗口。

### 测量 Unified 历史恢复和关闭

在 Linux 上运行 `make benchmark-history`，使用 Nix 时运行
`nix develop .#vte-oracle --command make benchmark-history`。
每次测量都创建一个 480×240 的 GTK 窗口，使用共享终端和等待输入的 `cat` 子进程。
预热 2 次，再记录 20 次。每次从临时文件恢复 64 条含中英文输出的命令，
检查所有记录，追加一条新记录后关闭窗口，再读回文件核对最新的 64 条记录。

`target/history.json` 保留原始样本、输入文件大小和进程峰值 RSS。
以下指标均为第 95 百分位，单位为微秒。

| 指标 | 计时范围 |
| --- | --- |
| `restore_p95_us` | 从发起恢复到同步读取和回放返回 |
| `after_paint_p95_us` | 从发起恢复到 GTK 绘制完成，且屏幕缓冲区包含最后一条命令的输出 |
| `close_p95_us` | 从卸载窗口内容到最后一个 pane 引用释放，包含历史保存 |

计时不包含创建终端、准备文件、追加记录和读回校验，也不单独测量子进程退出。
请等编译和其他高负载任务结束后再比较多次运行的结果。
恢复到绘制完成和关闭分别默认限时 100,000 微秒，进程峰值 RSS 默认上限为 262,144 KiB。
可通过 `FORGE_HISTORY_P95_US`、`FORGE_HISTORY_CLOSE_P95_US` 和
`FORGE_HISTORY_RSS_KIB` 调整。超限时会保留报告并返回失败。

### 测量 Block 卡片恢复和后台保存

运行 `make benchmark-block-history`。使用 Nix 时运行
`nix develop .#vte-oracle --command make benchmark-block-history`。
测试在 800×560 的 Xvfb 窗口中从临时文件异步恢复 8 张含中英文输出的压缩卡片。
每轮都核对命令和输出，随后追加一张未保存的卡片，关闭窗格并等待磁盘队列处理完成。
重新读取文件时，必须能按原顺序找回全部 9 张卡片。

预热 2 次后测量 20 次。`target/block-history.json` 保留原始样本、运行环境、
文件大小和峰值 RSS。以下时间均为第 95 百分位，单位为微秒。

| 指标 | 计时范围 |
| --- | --- |
| `enqueue_p95_us` | 发起加载到主线程提交读取任务后返回 |
| `applied_p95_us` | 发起加载到 GTK 应用历史的事件循环迭代结束，包含读取、等待调度和构建卡片 |
| `paint_wait_p95_us` | 历史应用完成到首帧可见，按每次测量的时间差计算 |
| `after_paint_p95_us` | 发起加载到最近一张卡片的输出处于视口内且 GTK 完成绘制 |
| `ui_close_p95_us` | 卸载窗口内容到主线程释放窗格并提交保存任务 |
| `close_p95_us` | 从开始关闭到磁盘队列越过保存任务，包含主线程关闭耗时 |

绘制等待时间是主循环观测到的间隔，包含调度开销。如果同一轮事件循环中已绘制出可见输出，
绘制等待时间记为零。每个样本都满足
`applied_us + paint_wait_us = after_paint_us`，各项的第 95 百分位则需分别计算。

写入初始文件、创建窗口、追加卡片和读回校验均在计时之外。Block 需要分别构建各张卡片的
命令和输出控件。`make benchmark-block-history` 默认首帧上限为 400,000 微秒，关闭上限为
100,000 微秒，进程峰值 RSS 上限为 262,144 KiB。分别使用 `FORGE_BLOCK_HISTORY_P95_US`、
`FORGE_BLOCK_HISTORY_CLOSE_P95_US` 和 `FORGE_BLOCK_HISTORY_RSS_KIB` 调整。
请在相同负载下比较同一场景的结果。Unified 与 Block 的记录数和绘制方式不同。

四个 GTK 基准每次运行前都会移除同名旧报告。若编译失败或校验未完成，目标路径不会残留旧数据。
超出性能阈值时，命令返回失败，仍保留本轮 JSON 供分析。

调试日志：

```bash
FORGE_LOG=debug target/release/forge
JTERM_PROF=1 target/release/forge
```

Linux 上可进一步使用：

```bash
perf record -g target/release/forge
perf report
```

## 调优建议

### 输出极多

降低 `max_visible_blocks` 和 `truncation_threshold_lines`，并开启压缩历史。命令自身可以落盘时，优先使用 `tee` 或日志文件，不要把无限流量长期保留在终端 widget 中。

### 内存优先

```toml
scrollback = 2000
max_visible_blocks = 50
lazy_load_threshold = 250
virtual_scroll_margin = 0
preserve_live_scrollback = false
```

### 交互优先

保留默认值；不要盲目增大 `virtual_scroll_margin`。底部状态栏的 Git 段在超大或网络文件系统仓库中仍可能有短暂等待，可整条关闭：

```toml
bottom_bar = false
```

## 已知架构瓶颈

- Block 完成记录使用多个 VTE widget 和多份输出表示，尚未实现 model-backed renderer recycling。
- 自管 PTY reader 已有约 256KiB 的队列上限和 8ms 积压调度间隔；仍需用 soak test 校验多 PTY 同时输出时的吞吐、公平性和输入延迟。
- 文件树枚举已移到 worker；命令面板打开时仍同步读取有大小上限的 JSONL 历史，极慢网络状态目录可能造成短暂停顿。
- `TermView` 的状态由较多 `Rc<RefCell<_>>` 回调共享，难以做纯 reducer 基准。

后续性能工作应先建立 parser microbenchmark、PTY soak test、固定虚拟显示的 GUI smoke benchmark，再以 byte budget 和 frame time 为验收指标。
