# forge

新版 Shared Eva 默认启用，由 JWM 随图形会话启动共享协调器。Anvil、Forge、Ember、Frost 和已启用共享模式的 Aether 连接同一协调器。设置 `eva_companion_enabled = false` 并重启窗口可关闭。旧本地 Organism 仅在显式关闭 Shared Eva 后使用。

想遛一遛 Eva？点右上角的 **Eva**，勾选 **Follow mouse**，关掉面板后在本地终端里移动鼠标。无需按住鼠标键。Eva 会追到光标旁，靠近边缘时会换边。移出终端区或取消勾选就恢复平常的显示方式。开关只在当前窗口生效，默认关闭，不影响跨窗口跟随。静态或系统减少动画时，位置直接更新。

常驻角色会根据可用空间切换 40×22、16×6 和 9×4 三档尺寸。缩放时保留当前动作，最小一档也能完整显示任务标记。连接支持任务状态标记的协调器后，Eva 会用 `RUN`、`REVIEW?`、`FAIL`、`OK` 区分当前任务的运行、待审阅、失败和短暂成功反馈。运行中的点不代表完成进度。等待审阅时 Eva 会睁大眼睛。任务失败后，雨点会停，失败标记会保留到状态变化。旧版协调器仍可显示普通姿势。任务结果出现时，Eva 会尽量保持原来的位置和尺寸。遇到输入区或其他控件时，优先让出空间。

Eva 工作卡以两列按钮提供十段全屏 ASCII 动画。面板与工作区侧栏配色一致，系统开启高对比度时保留原生控件配色。选 **Paper plane** 看 Eva 追着纸飞机转头，选 **Rain shelter** 看它撑伞躲雨。按 **Esc** 可提前返回。舞台会随窗口大小切换布局。播放中开启减少动态效果会停在当前姿势，到时自动退出。表演使用当前皮肤，不会发送对话或运行命令。

在 Eva 工作卡的记忆管理区为当前终端明确指定项目后，打开 **Project plans** 可编写、审阅和退役依赖计划。就绪节点可绑定当前 Eva 建议，收到绑定回执后通过 **Approve task for this node** 取得任务草稿。保存和启动仍由任务编排器及队列控制。

在 **Transfer plan control** 中，接收端先显示本窗格地址。把该地址填入同项目控制端的 **Destination pane address**，审阅计划并生成转移码，再在接收端输入转移码并认领。原节点的执行和验证回执随计划保留。

forge 是一个面向开发工作流的原生 GTK4 终端。它默认使用 Unified 视图，在连续滚屏中保留命令导航；也可切换到普通 Shell、Block 分块或 Chat 气泡视图。

## 用手机操作终端

Linux 下使用带有 `terminal` 子命令的 `jwm-remote`。在可信 Wi-Fi 内用同一用户启动共享，手机扫码并输入 8 位配对码，即可查看已打开的 Forge 标签。

```bash
jwm-remote terminal serve --apps forge --allow-lan
```

新版手机页面在只读时可点顶部放大镜暂停并查找画面，关闭查找即可恢复实时输出。启用输入后，点键盘按钮可固定方向与翻页键，输入框上方会显示草稿的 UTF-8 字节数。连接恢复后请重新核对目标。

需要操作时加 `--allow-input`，再在手机上核对目标并启用输入。输入直接送到选中的终端，可能以当前用户身份执行命令。电脑按 Ctrl+C 停止共享。敏感会话可用 `JTERM_REMOTE=off forge` 单独启动。跨网络或跨机器使用请看[五终端公网中继与手机配对](https://github.com/beamiter/jwm/blob/HEAD/docs/terminal-remote.zh-CN.md)。

## 跨终端共享一个标签

Linux 上需要支持 `terminal session` 的 `jwm-remote`。如果本机已运行五终端手机服务，可以直接使用。否则，在一个单独的终端运行 `jwm-remote terminal session serve`。要允许协作者输入，启动服务时加 `--allow-input`。

1. 右键单击要共享的 Forge 标签，选 **Share to Pool / Manage…**。分屏时只共享选中的窗格。核对预览，选 `1` 只读、`2` 提案或 `3` 编辑。编辑允许以你的账户执行命令，需输入 `edit` 确认。回车接受默认会话名。
2. 在管理页点 **5 补齐**，其余四端中缺少的镜像会在本机打开。只想开 Ember 时，点 **Ember** 或输入 `ember` 并回车。也可用 ↑↓ 选择、Enter 确认。请保持源标签运行。
3. 镜像顶栏显示「直接输入」时，按键会发往源窗格。`Ctrl+O` 查看成员和按键，在信息页按 `Tab` 可切换「本地只看」，按 Esc 返回。`Ctrl+T` 申请或释放专注输入，`Ctrl+G` 切换到提案板，默认回车只发布想法。`Ctrl+Q` 仅断开当前镜像。
4. 要结束共享，在原标签重开 **Share to Pool / Manage…**，选择结束并按提示确认。单独关闭管理标签不会结束共享。

**接入共享池**　右键普通标签，选 **Probe Session Pool…**。等待配对设备响应时，可先接入本机会话。按 `/` 或 `Ctrl+F` 筛选，例如输入 `app:forge is:free` 并回车，查找有空位的 Forge 会话。点一行直接接入，或用 **m** 多选、**s** 核对、**o** 分窗口打开。按 **r** 刷新时保留仍可接入且来源、发布入口和权限未变的勾选。输入只发往聚焦的镜像。

**跨设备共享**　配对后，在源标签的共享预览中选 **v 公网只读**、**t 公网提案** 或 **w 公网可控**，核对设备后确认。提案权限允许讨论，不能执行命令。两端升级 `jwm-remote` 后，每条发布最多同时接入 4 个公网镜像。单独的中继邀请仍限同时接入 1 个镜像。选 **x** 撤回公网发布，保留本机共享。参见[共享池配对与多选](https://github.com/beamiter/jwm/blob/HEAD/docs/terminal-session.zh-CN.md)。

**回看画面**　镜像中按 `Ctrl+N` 回放本机暂存的最近画面，←→ 逐帧查看，按 `/` 跨帧搜索，Enter 跳到原画面的命中位置，Esc 返回实时画面。`Ctrl+F` 搜索输出，↑↓ 切换匹配行，PgUp 加载更早的历史。新版源窗格支持 Shift+← 等组合键。

**指定主笔**　镜像按 `Ctrl+O` 查看连接编号。源端在管理页选 **g** 再选 **w**，选中一位在线编辑者，核对编号后输入 `writer`。仅该连接可以向共享终端输入。主笔离开时自动暂停共享输入。在成员页选 **a** 并输入 `edit` 取消指定，保持原有暂停状态。

**管理成员**　源端管理页选 **g**，再选 **l** 锁定接入。已有连接继续工作，新连接和重连都会被拒绝。锁定后可选中单个连接并输入 `remove` 移除。在成员页选 **u** 并输入 `open` 解锁，仍有效的邀请和发布可再次使用。

要暂停镜像和 agent 输入，在源端管理主页选 **p**。选 **u** 并输入 `edit` 恢复。镜像显示「输入已恢复」后按 Ctrl+G 继续。选 **+** 可以给当前共享续时。

### 从命令行打开其余四端

在同一账户的图形桌面另开一个 shell，逐行运行。按应用、PID 和窗格号核对源标签，用列表中的窗格 ID 替换 `PANE_ID`，再用共享回执里的会话 ID 替换 `SESSION_ID`。已有共享可跳过第二行。

```bash
jwm-remote terminal session list
jwm-remote terminal session share PANE_ID --role edit --minutes 120
jwm-remote terminal session open SESSION_ID
jwm-remote terminal session status SESSION_ID
```

只有一个 Forge 共享时也可以用 `jwm-remote terminal session open forge`。默认跳过在线的同名终端，显示名由参与者自报。加 `--to ember` 另开一个 Ember，加 `--to all` 另开四个窗口。对照源标签的新输出确认同步，详见[核对在线成员和排列窗口](https://github.com/beamiter/jwm/blob/master/docs/terminal-session.zh-CN.md#从当前标签打开其余四端)。

## 启动与输入

打开空白 Block 终端就可以直接输入，第一条命令仍由底部的 Shell 处理。
点击 **Use this shell** 可收起欢迎区，继续使用当前终端。**Connect over SSH**
打开远程主机选择或配置提示，**New shell** 在新标签中打开终端。
可用空间不足时显示精简提示。开始输入后，引导会自动消失。

### 动态壁纸

点击欢迎卡片底部的主题缩略图，从十二张预览中选择壁纸。悬停或用方向键浏览时，大背景会即时预览，按 Enter 或点击后才会记住选择，按 Esc 取消并恢复原主题。Forge 会记住选择。工作时可从 **Settings → Terminal & Blocks → Wallpaper** 切换。

默认主题 **Winter** 会飘雪。**Christmas** 有在雪地上走动的驯鹿，**Aura** 的四色光晕每 6.4 秒呼吸一次。还可选择 **Rain** 雨夜玻璃、**Aurora** 北极光、**Sakura** 樱花、**Ocean** 深海、**Meteors** 流星雨、随本机时间变化的 **Daylight**，以及 **Dunes** 日落沙丘、**Fireflies** 森林萤火和 **Orbit** 行星星环。配置文件中的 `welcome_theme` 使用小写主题名，例如 `welcome_theme = "aurora"`。

Block、Chat、Unified 和 Shell 默认沿用淡化的壁纸，保留终端配色。取消勾选 **Keep background** 或设置 `workspace_wallpaper = false` 即可仅在欢迎页显示。Codex CLI 等程序切到备用屏幕时，默认底色仍会透出壁纸。程序指定的背景色、反色文本和选区保留原样。退出备用屏幕后恢复平时的壁纸亮度。移动鼠标时，光晕或粒子会随指针变化。输入、滚动和绘制负载升高时，动画会降低帧率。窗口失焦或系统关闭动画时，壁纸暂停，Daylight 仍每分钟更新。

Shell、Block、Unified 和 Chat 使用同一套终端配色。双击可选取路径和行号、网址、命令参数或中文词段。按住第二次点击向两侧拖动，可以整词扩展或缩回选区。普通文件预览会等待双击判定，避免选词时打开侧栏。Ctrl 点击仍可直接操作。

按 `Ctrl+Shift+P` 打开命令面板，输入 `wallpaper:` 或 `壁纸：` 浏览 12 个场景。每行都有中英文名，**Current** 标出当前选择。输入 `wallpaper:aurora`、`壁纸：极光` 或 `极光` 可直接定位。也可输入部分名称，如 `壁纸：花`。按 Enter 保存场景并显示工作区壁纸，保留已有的动画偏好。按 Esc 取消。指定的场景不存在时，回车不会执行其他命令。

用 `wallpaper:show`（显示壁纸、**Show wallpaper**）和 `wallpaper:hide`（隐藏壁纸、**Hide wallpaper**）控制工作区背景。重复执行同一操作时，显示状态保持不变。可在 `[keybindings]` 中分别设置 `show_workspace_wallpaper` 和 `hide_workspace_wallpaper`。原有的 `wallpaper:toggle`、`wallpaper:motion`、`wallpaper:next` 和 `wallpaper:previous` 仍可用。

场景搜索只在常规和命令模式下生效。`@` 历史、`:` 工作流和 `?` AI 模式保留各自含义。安全模式下不能修改壁纸。

在命令面板（`Ctrl+Shift+P`）中搜索 `壁纸动画`、`切换壁纸动画` 或 **Toggle wallpaper animation**，即可暂停或恢复欢迎页和工作区的动画。也可在设置中取消勾选 **Animate wallpaper**，或设置 `wallpaper_animation = false`。默认开启动画，可在 `[keybindings]` 中为 `toggle_wallpaper_animation` 自定义快捷键。

暂停会保留画面，换主题、隐藏再显示壁纸或重启后仍沿用该偏好。壁纸和宠物动画可分别控制。恢复播放时仍遵循系统减少动态效果的设置。Daylight 在静止时仍按分钟更新，日出和日落时湖面的两处倒影会逐渐交替。

命令面板还提供 **Copy current directory**（复制当前目录）、**Toggle workspace wallpaper**（切换壁纸）、**Next wallpaper**（下一张壁纸）和 **Previous wallpaper**（上一张壁纸）。复制使用打开面板时的原窗格，确认时再次核对当前窗格和隐私状态；远程窗格只复制它报告的目录。目录不可用时会提示原因。壁纸动作在关闭欢迎页后也能使用，上一张、下一张会自动打开工作区背景并保存选择。

这四项动作默认不占快捷键。可在 `[keybindings]` 中配置 `copy_current_directory`、`toggle_workspace_wallpaper`、`next_wallpaper`、`previous_wallpaper`。

## Agent Workspace

在托管的 CLI 会话中按 `Ctrl+]` 可分离当前视图，让进程继续运行。在同一台机器、同一用户
和同一 Workspace 状态目录下，运行 `forge --jterm-live-sessions --table` 查看会话，
或运行 `forge --jterm-reattach --pick` 按编号接回已分离的终端。输入编号再按回车，
按 `Esc` 或 `q` 可取消。Anvil、Forge、Ember、Frost 和 Aether 都支持这两个选项。
如果原进程已经重启或被其他视图接回，请重新打开列表选择。

会话较多时，给上面任一命令加上 `--filter "codex 发布"`。
每个词都要出现在提供方、标题或运行编号中，英文忽略大小写，终端输出不参与筛选。
例如 `forge --jterm-reattach --pick --filter "codex 发布"` 会从 1 开始给匹配的已分离会话编号。
即使只匹配一个会话，也要输入编号并按回车才能接回。

展开左侧 **Agent Workspace**，点带终端图标的 **Codex CLI**，即可只看 Codex CLI 会话。
也可按 `Ctrl+Shift+P`，输入 `codex cli`，选择 **Show Codex CLI conversations**，直接定位到侧栏搜索框。
项目、搜索词、置顶和活动筛选会保留。再点一次 **Codex CLI**，恢复之前的会话类型和提供方。
筛选不会启动或恢复会话。要自定义快捷键，绑定 `open_codex_sessions`。

在可见的本地终端中按 `Ctrl+Shift+P`，搜索 `open codex`、`agy` 或 `antigravity`，选择 **Open Codex CLI in new tab** 或 **Open agy CLI in new tab**。新标签在当前终端的本地工作目录启动对应的交互式 CLI，原标签的输入保持不变。
这两个命令默认不占用快捷键。可在 `[keybindings]` 中使用 `open_codex_cli` 和 `open_agy_cli`，也可使用跨终端别名 `"agent:launch:codex"` 和 `"agent:launch:agy"`。
程序须已安装在桌面环境 `PATH` 的绝对路径中。私密标签、远程会话、安全模式或无法确认本地目录时不会启动。

若想继续最近一次对话，在命令面板搜 `resume codex` 或 `resume agy`。**Resume Codex CLI in new tab** 和 **Resume agy CLI in new tab** 分别在当前本地目录运行 `codex resume --last` 和 `agy --continue`。由 CLI 按自身规则选择会话，可能要求登录或提示没有记录。不会自动发送草稿。可绑定 `agent:resume:codex` 和 `agent:resume:agy`，也可使用 `resume_codex_cli` 和 `resume_agy_cli`。

默认左侧会话导航统一列出本地 Codex / Claude CLI、共享 API 对话和 Agent 任务；单击在中央打开真实会话。支持项目/搜索筛选、置顶、共享草稿、托管 CLI 的 Ctrl+] 断开与跨端重连，API / 原生 Agent 使用 Enter 换行、Ctrl+Enter 发送。API / 原生任务由共享 host 托管，关闭视图不重发请求；会话详情提供精确历史搜索、版本化 Context、审阅后新建 handoff、Changes / Run 证据和显式依赖队列。详见 [Agent Workspace 使用与架构](docs/AGENT_WORKSPACE.md)。

在会话侧栏打开远端工作区，连接已验证的 SSH 主机后，在 **Project working set** 输入
远端项目的绝对路径。选择 **View terminal screen** 查看当前画面，或在原端释放写入权后
选择 **Continue terminal here** 续接同一个终端。**Detach terminal**、修改项目路径或
关闭该窗口会释放写入权。远端需要运行支持项目续接的 `jterm-sessiond`。

## 能力概览

- 原生 [Vim9 GUI buffer](docs/VIM9_IDE.md)：默认只保留编辑区，IDE 控件/面板可在 `[vim9]` 中逐项开启；真实 Vim 9 编辑语义 + GTK/Pango 原生 buffer 渲染（读取 GUI RGB 高亮、编辑器字体/行距、连字、原生输入法预编辑；复杂视图明确回退兼容显示），GTK 项目/缓冲区导航、全项目模糊快速打开、行列跳转、Vim 双向分屏、受保护的缓冲区关闭、保存全部后构建、项目搜索、诊断定位、异步构建与输出，以及按 Vim 实际能力启用的语言服务按钮。在本地交互命令行运行 `vim` 自动打开原生 GUI（保留参数、目录和退出码）；也可用 `forge --ide ~/project` 或 `Ctrl+Alt+I`。触摸板保留小数位移，Wayland 下快速滑动后可惯性滚动，再次触碰或拖选即停。中文候选框跟随预编辑文字中的插入光标。
- Block、Chat、连续滚屏 Unified 和普通 Shell 四种终端视图
- Unified 专用命令导航条：实时/阅读历史状态、未读完成计数、前后命令、复制当前命令、Find、Browse 和返回实时
- 标签页、混合后端分屏、方向导航、缩放、前台进程关闭确认与多窗口独立会话恢复
- 拖动普通单-pane 标签到目标 pane 四边即可无损并入分屏；拖动分屏标题栏回标签栏即可恢复为普通标签。短暂悬停会预览目标页，取消或中心释放不会重启、复制 PTY
- 跨命令块搜索、失败/慢命令筛选、只记录元数据的 JSONL 命令历史
- 搜索栏 Preview：在有界、冻结的已完成记录保留文本中逐个高亮同一行的重复匹配；不改变原生终端选择
- 跨终端区域拖选以整区轮廓标记，按显示顺序复制完整保留文本；单区域仍使用原生按字选区，不抢占 PRIMARY
- 活动选择卡片常驻 Review selection 操作；审阅关闭后恢复原历史操作焦点，保留滚动和未读状态
- 原生 Block review：完整命令、工作目录、完成/捕获来源，以及按历史顺序审阅与安全复制多选命令
- Block / Unified 输出审阅：明确选择两次命令比较输出，或仅导出所选记录为 Markdown / JSON
- 统一模糊面板：动作、历史、YAML/TOML workflow 和自然语言命令入口
- 可执行 `.jtnb.md` Notebook，逐 cell 运行/停止并分离 stdout 与 stderr
- 基于现代 GTK4 列表模型的异步文件树、Git 分支/脏状态条、长命令桌面通知
- SSH 主机选择、连接复用与自动重连
- JWM 远程桌面会话、授权来源切换和性能状态
- 可选多 provider AI、可搜索和归档的多会话 Chats 库，以及绑定当前 Block pane 的原生 Shell Agent；每条候选命令均可编辑且需单独批准
- 配置热重载、可覆盖的应用动作快捷键、四种终端模式共用同一套主题与 ANSI 配色，保留 `default`（`dark` 的别名）和 `gruvbox-light`
- CJK 输入法和 Unicode 安全的搜索/通知显示

分屏继承当前窗格的终端视图，并可继续嵌套。每个可见 pane 都独立拥有并清理其进程，关闭 pane、标签或窗口前会统一检查前台任务。

打开命令面板（`Ctrl+Shift+P`），搜索 `>Remote desktop` 并输入 JWM 主机地址。Forge
使用 PATH 中的 `jwm-remote` 和默认 JWM 密钥，也可填写密钥文件路径。连接默认只读。
X11 会话可显式启用键盘和鼠标，点击 viewer 画面接管，移出画面或点击面板的
**Release Input** 交还。面板可切换主机授权的来源，显示实际编码、分辨率和呈现数据。
Wayland 的显式键鼠授权限于固定来源。释放后可继续只读观看。
点击 **Disconnect** 或关闭面板会结束会话，画面由独立的原生 viewer 窗口显示。

Ctrl+滚轮按鼠标位置独立缩放：顶部栏与侧栏共用一组字号，主内容区（含分屏、Block/Chat/VTE）为另一组；基础字号与倍率分别保存并在重启后恢复。普通滚动不变，字号快捷键仍控制主内容区。

附加字体回退列表不会再把多余空格当作字体名的一部分，缺失主字体时可正确解析显式回退字体。

默认字体 `JetBrainsMono Nerd Font Mono` 未安装时，运行时自动使用系统 `Monospace` 等宽字体；
不会改写配置或覆盖自定义字体/字体列表。安装字体后重启即可使用。

## Unified：连续终端中的命令导航

Unified 在一个持续运行的共享终端中保留命令、输出和 shell 提示符。终端上方的紧凑导航条
占用独立布局空间，显示 `Live` 或 `Reading history`；阅读旧输出期间完成的新命令会累积
未读计数。`Return to live` 回到原生滚屏底部、清除未读并把输入焦点交回同一 pane。
普通滚轮、原生文本拖选、shell 编辑键和现有 `Ctrl+Up` / `Ctrl+Down` 滚动语义保持不变。

`Previous command` 从实时位置选择最近完成的命令。此后前后按钮按保留记录顺序逐条移动，
不循环；在最新命令之后按 `Next command` 会返回实时。同一屏中的多个命令仍各有自己的
导航身份。手动滚动或开始 Find 会释放原导航记录；再次导航时，从当前视口中已有明确位置
证明的命令头选择方向邻居。若终端重排、重置或历史淘汰使位置无法证明，导航会明确提示，
可以通过 `Browse` 查看保留记录及仍可用的输出快照。

`Copy current command` 仅复制明确导航到、仍保留的完整命令，保留原始换行，不改动终端
文本选区。没有当前命令、记录已淘汰、命令来源已截断、超过 256 KiB 或包含隐藏控制字符
时不会复制部分内容。Find、Preview 和 Browse 均绑定到点击导航条的 pane；在其他分屏
仍有输入焦点时也不会搜索或复制错终端。退出 Find 后，搜索栏仍持有焦点时会回到其原 pane。

按 `Ctrl+Shift+F` 打开 Find。搜索框聚焦时，按 `F3` 或 `Enter` 查看下一处匹配，
按 `Shift+F3` 或 `Shift+Enter` 查看上一处。焦点回到终端后，F3 仍交给终端应用处理。
计数末尾的 `+` 表示结果不完整。若已完成命令的扫描因超时中断，从最后一项前进或从第一项后退可重试。
重试仍受结果数量等上限约束。
浏览已完成的命令和输出时，Find 会复用本次搜索记录的位置。即使相邻匹配连成一片高亮，仍可逐个跳转。
关闭搜索栏会清除尚未提交的输入法预编辑文字。

全屏终端应用进入 alternate screen 时，导航条自动隐藏并重新同步终端网格；退出后恢复。
下列动作也可从命令面板找到，或在 `[keybindings]` 中自定义，均不占用新的默认快捷键：

| 动作 | 配置键 |
| --- | --- |
| Previous command | `previous_command` |
| Next command | `next_command` |
| Return to live | `return_to_live` |
| Copy current command | `copy_current_command` |

## 比较两次命令与导出所选记录

在命令面板选择 **Review and compare command output**，或点击 Unified 导航条的输出审阅按钮。
审阅窗列出当前 pane 保留的最近 256 条记录，以及已选中的更早记录；可按命令、目录和记录 ID
筛选。Block 模式沿用已选卡片，Unified 模式预选明确导航到的命令，然后用复选框补选另一条。
选择只发生在审阅窗内，不改动终端文本选区、滚动位置或 shell 输入。

选择 **恰好两条命令** 后点击 **Compare 2 outputs**，按终端先后顺序显示 Before / After、
命令、目录、退出状态，以及逐行 `+` / `-` 差异与增加、删除、相同行数。同名命令仍按记录 ID
区分。比较是冻结的只读结果；修改选择会立即清空旧报告，再次比较才获取新的保留快照。
缺失快照会明确提示；已截断的尾部或前缀、比较预算限制以及粗略对齐均会标记，不能当作完整输出一致。

**Export selected Markdown / JSON** 只导出勾选的 1–64 条记录，按原终端顺序保存稳定 ID、
命令、目录、退出/捕获信息和仍保留的输出。JSON 明确区分“输出不可用”和“可用的空输出”，
并记录 `output_truncated`；Markdown 直接说明缺失与部分保留。单次文件上限 8 MiB，超过时
拒绝整份导出，不会悄悄少导出几条。文件保存到 `$XDG_DATA_HOME/forge/exports/`
（未设置时为 `~/.local/share/forge/exports/`），完成后显示完整路径；同秒重试不会覆盖已有文件。

命令面板同时提供以下可自定义、默认不占快捷键的动作。若尚未选择记录，导出动作先打开审阅窗：

| 动作 | 配置键 |
| --- | --- |
| Review and compare command output | `compare_selected_outputs` |
| Export selected command records as Markdown | `export_selected_markdown` |
| Export selected command records as JSON | `export_selected_json` |

源 pane 与记录身份在打开时绑定。记录被淘汰后会保留一个明确的不可用选择项，取消它才能继续；
导出与比较都不会把邻近的新记录当作原选择。普通 Shell 视图不保留此类结构化记录，因此没有该能力。

## 终端多媒体

实时 GTK 终端支持 Kitty 图形、SIXEL 和 OSC 1337 内联文件。内联文件在 Base64
编码前最大为 4 MiB。GIF 与短视频在终端无新输出时也会继续播放。彩色 Emoji
需要系统安装 Noto Color Emoji 等彩色字体。

播放 H.264、AV1、VP9 视频需要支持 `fd` 协议的 FFmpeg，例如 Debian 13
提供的 FFmpeg 7.1。请确保 `/usr/bin/ffmpeg` 和 `/usr/bin/ffprobe` 可用。
声音默认关闭。安装 `/usr/bin/ffplay` 并在启动 Forge 前设置 `JTERM_MEDIA_AUDIO=1`
即可启用音频。实时主窗格播放一次，历史记录和只读视图保持静音。
`JTERM_MEDIA_HWACCEL` 默认为 `auto`，可设为 `vaapi`、`cuda` 或 `qsv` 指定加速方式，
也可以设为 `off` 使用软件解码。硬件解码不可用时会回退到软件解码。

长视频发送脚本位于 [jterm_core](https://github.com/beamiter/jterm_core) 仓库。
在 Forge 中进入该仓库目录，运行 `python3 scripts/stream_media.py movie.mp4`
即可通过 PTY 分段传输长视频。

对于可信的终端输出，还可在 Forge 仓库中使用
`cargo build --locked --features gstreamer` 构建原生 GTK 播放路径。启动前设置
`JTERM_MEDIA_GTK=auto`，Forge 会依次尝试 VA 和无状态 V4L2 硬解，并通过
DMA-BUF 直接导入画面。若无法建立兼容的播放管线，Forge 会改用 FFmpeg。
设置 `JTERM_MEDIA_GTK=gl` 可在软件解码和上传后共享 GL 纹理。硬件要求与实测方法见
[GTK 播放指南](https://github.com/beamiter/jterm_core/blob/master/crates/jterm_gtk_view/README.md)。

在没有可见 GPU 的本地 Linux X11 环境中，Forge 优先使用 GTK 的 Cairo
渲染器，避免启动时在 CPU 上编译着色器。手动设置的 `GSK_RENDERER` 优先。

## 构建与运行

推荐使用仓库提供的 Nix 开发环境：

```bash
nix develop
cargo run
```

Linux 上也可以在安装 GTK4、libadwaita、PCRE2 与 `pkg-config` 开发包后直接使用 Cargo。

GTK4 栈要求 glib >= 2.80、pango >= 1.52、gtk4 >= 4.14、libadwaita >= 1.5。
发行版提供的开发库版本低于要求时，可以用 Nix 工具链构建。
运行 `./scripts/bootstrap_deps.sh` 一键准备依赖：

```bash
./scripts/bootstrap_deps.sh            # 配好推荐工具链（Nix）
./scripts/bootstrap_deps.sh --check    # 只检测缺什么，不安装
./scripts/bootstrap_deps.sh --backend system --install   # 改用发行版系统包
```

脚本默认使用 Nix（精确固定匹配的库版本、不污染系统包），也可用 `--backend system`
改装发行版 `-dev` 包。

完整本地质量门禁由核心验证和扩展安全检查两部分组成：

```bash
make verify
make security
make test-display
```

`make verify` 运行格式、测试、独立 Xvfb 下的真实 GTK/VTE 回归、Clippy、Rustdoc、
release 构建、shell 语法和已跟踪文本隐私
检查；`make security` 通过与 CI 共用的入口对主程序和 ASCII organism 原型的已提交
`Cargo.lock` 运行 warnings-denied RustSec、依赖策略/许可证/来源门禁、重复依赖审计与
ShellCheck，不会在检查过程中解析出另一份依赖图。
生产构建和独立集成测试使用主 Cargo 清单。`make test` 和 `make test-display` 同时提供
仓库内的控件对照测试，使用 `vte-oracle` Nix 环境和独立 Cargo 清单。
`make test-display` 在独立 Xvfb 会话中逐项运行显示回归。只需运行轻量隐私检查时
可使用 `make privacy`。
在开发环境中单独验证 JVide 标题栈与敏感文件名隐藏规则，可运行
`cargo test --locked --test terminal_entry jvide_title`。

`make package` 使用宿主 Cargo 与系统 GTK 开发库。发行归档按兼容系统的动态库
ABI 分发，不能把 Nix store 解释器/RPATH 烘进裸二进制。日常构建和验收仍使用上面的 Nix 门禁。

安装脚本默认优先使用 Nix；没有 Nix 时自动退回 Cargo。已有配置仅在字段结构变化时备份并替换；仅默认值、注释或顺序变化时保留原配置。使用 `--no-config` 可始终保留自定义配置：

```bash
./scripts/install.sh
./scripts/install.sh --backend cargo
./scripts/install.sh --binary /path/to/forge   # 跳过构建，安装已有产物
./scripts/install.sh --prefix /opt/forge --no-config
./scripts/install.sh --dry-run
```

无参数源码安装统一使用 `~/.local/bin/forge`，显式 `--prefix` 时二进制改为
`PREFIX/bin/forge`；安装与卸载使用同一规则。脚本同时安装 `forge-support-bundle`，并把
shell 集成、内置 workflow 和欢迎 Notebook 安装到 `~/.local/share/forge/`；安装器会自动纳入
共享加载器接受的全部 `.toml` / `.yaml` / `.yml` 示例，卸载时只移除这些自带文件并保留同目录的用户 workflow。配置使用
`0600`。即使桌面设置了自定义 `XDG_DATA_HOME`，运行时也会把这个默认安装位置作为兼容搜索层，
因此不会在删除源码 checkout 后丢失示例或 Notebook。脚本支持 `DESTDIR`、`XDG_CONFIG_HOME`
和 `CARGO_TARGET_DIR`；使用非默认 prefix 时可通过 `FORGE_ASSET_DIR` /
`FORGE_WORKFLOW_DIR` 指向对应的 `share/forge` 目录。
同一套 workflow 资产收集器也用于 Nix、Flatpak 和可重定位 release bundle；发布包回归会实际完成打包、
解包、私有 HOME 安装与卸载，阻止某个通道退回只复制 `.yaml` 或手写文件名。

`--binary` 输入必须是可读、非符号链接的普通文件。Bash 的初始 no-follow 检查与 open
本身并非原子操作；只有成功打开且用 GNU `stat` 复核路径和描述符指向同一设备号/inode 后，
之后替换路径名才不会改变通过 Linux `/proc/self/fd` 复制的 inode。目标文件先在同目录用
`mktemp` 写完，再由 GNU `mv -T` 原子替换；rename 前失败或退出会清理临时文件并保留旧版。
rename 是二进制更新的提交点：只保证提交前失败/退出保留旧目标并清理未提交临时文件；
之后若其他资源安装失败，不会回滚已经提交的二进制。
支持工具、shell 集成、workflow、Notebook、AppStream 与图标也都在目标目录内先写入
mode 正确的临时文件，再原子 rename；所有源文件在构建和首次写入前完成预检。
首次配置用同目录临时文件加无覆盖硬链接原子发布：若另一个进程先创建
`config.toml`，安装器保留并报告并发赢家。`--binary` 拒绝零字节文件，且不能与显式
`--backend` 同用。非根 `DESTDIR` 会先折叠重复 `/` 和词法 `.` 段，再从 `/` 起检查其
完整既存祖先链；任何符号链接都会在安装写入或卸载删除前被拒绝（`--purge-config` 的
递归根也先整体预检）。这是既存状态预检，不承诺抵御检查后的并发路径替换；普通主机
安装/卸载不套用这条打包边界策略。`--prefix`、`--bin-dir`、XDG 路径与 `DESTDIR` 必须是
无控制字符、无词法 `..` 段的绝对路径；运行时路径仍可含空格、Unicode 与 `.` 段。
卸载默认保留用户配置、状态与历史：

```bash
./scripts/uninstall.sh
./scripts/uninstall.sh --purge-config   # 明确删除全部配置和状态
bash scripts/test-install-paths.sh      # 私有 DESTDIR 安装/卸载合同
```

### 桌面集成（应用列表里的图标）

`./scripts/install.sh` 默认一并安装桌面集成，无需额外步骤，安装后 forge 就会出现在
GNOME/KDE 的应用列表里，可以搜索、点击启动、固定到 dock：

| 安装内容 | 位置（默认 prefix） |
| --- | --- |
| 启动器条目 | `~/.local/share/applications/io.github.beamiter.forge.desktop` |
| 应用图标 | `~/.local/share/icons/hicolor/{scalable,128x128,256x256}/apps/io.github.beamiter.forge.*` |
| AppStream 元数据 | `~/.local/share/metainfo/io.github.beamiter.forge.metainfo.xml` |

安装时脚本会把 `Exec=` / `TryExec=` 改写成二进制的绝对路径（系统 prefix 如 `/usr` 除外），
因为桌面会话的 `PATH` 在登录时就固定了：若 `~/.local/bin` 不在其中，`TryExec=forge`
会失败并让条目**整个从应用列表中消失**——这是"装好了却找不到图标"最常见的原因。
随后脚本会校验条目并刷新 `update-desktop-database` 与 `gtk-update-icon-cache`（陈旧的图标
缓存会盖住刚装进去的图标）；`DESTDIR` 打包场景下跳过刷新，交由包管理器处理。
`--no-desktop` 可只装二进制。

自检与手动刷新：

```bash
desktop-file-validate ~/.local/share/applications/io.github.beamiter.forge.desktop
gtk-launch io.github.beamiter.forge          # 按启动器条目实际启动一次
```

图标若一时没刷新，注销重登（或 X11 下 `Alt+F2` → `r` 重启 GNOME Shell）即可。
Wayland 下窗口按 app_id 与条目关联，X11 下则依赖 `StartupWMClass=forge`——GTK4 的
X11 `WM_CLASS` 取自程序名而非 application ID，写成 application ID 会导致 dock 里出现
一个没有图标的重复条目。

`nix build` / `nix run` 分别构建和启动 flake 中的默认 package/app，
`nix flake check` 验证同一 package。离开 `nix develop` 后，可用宿主系统工具链生成
确定性、带 SHA-256 的本地安装归档：

```bash
make package
(cd target/dist && sha256sum --check *.sha256)
```

该归档支持换目录安装，运行时依赖兼容的 GTK4、libadwaita 和 PCRE2 系统库。


## Flatpak 与桌面集成

项目使用稳定应用 ID `io.github.beamiter.forge`，提供 desktop、AppStream、
SVG/PNG 图标以及可复现 Flatpak 清单。Flatpak 中的 Shell、SSH、Git、curl
和通知命令通过 `flatpak-spawn --host` 运行，因此终端操作的是宿主环境而
不是一次性沙箱；原生安装路径保持直接执行。内置 shell 集成、workflow 和
欢迎 Notebook 一并安装在 `/app/share/forge/`。

```bash
flatpak-builder --user --install-deps-from=flathub --force-clean \
  --disable-rofiles-fuse --repo=flatpak-repo flatpak-build \
  packaging/flatpak/io.github.beamiter.forge.yml
flatpak build-bundle flatpak-repo io.github.beamiter.forge.flatpak \
  io.github.beamiter.forge
```

权限模型、宿主桥接、安全边界、安装命令与已知限制见
[Flatpak 指南](docs/FLATPAK.md)。

## 启动与配置

在设置的 **New tab · Ctrl+Shift+T** 中选择 Shell、Block、Unified 或 Chat。
点击顶栏的其他模式会在当前目录新建标签，原会话和默认设置保持不变。
命令面板提供 **New Shell tab**、**New Block tab**、**New Unified tab**、**New Chat tab**，
每次新建本地标签页，包括当前已选中的模式。它们保留已保存的默认模式。
可通过 `[keybindings]` 中的 `new_shell_tab`、`new_block_tab`、`new_unified_tab`、`new_chat_tab`
配置快捷键，默认均未绑定。安全模式禁用这些请求。
`terminal_mode` 和 `--mode` 支持 `shell`、`block`、`unified`、`chat`，也兼容旧写法 `vte`。

用 `forge --terminal ~/project` 单独打开 Shell 窗口。在里面运行 `vim` 会留在终端，
仍加载你的 vimrc 和 Simple 插件。这个窗口不恢复或保存会话快照，原有偏好和
`forge --ide` 入口保持不变。若想默认这样打开 Vim，见[纯终端配置](docs/VIM9_IDE.md#terminal-vim)。

在本地交互式 Shell 里运行新版 [JVide](https://github.com/beamiter/JVide)
的 `jvide --tui src/main.rs:12`，标签和窗口标题会跟随活动窗格，显示当前
文件名和未保存标记 `[+]`。退出 Vim 后恢复 Shell 标题。自定义标签和隐私
设置仍然优先。Forge 通过 `JTERM_JVIDE_TUI=title-v1` 告知 JVide 支持这种
临时标题，远程启动、脚本和 Flatpak 跨环境启动不会获得这项声明。
左侧工作区切换菜单打开时，当前标签和后台标签的文件名与状态标记会直接
更新，保留正在选择的菜单项。私密标签的菜单项和悬浮提示只显示 `Private`。
重命名私密标签时输入框留空，取消或提交空名称均保留原来的标题。
文件名较长时，标题栏和切换菜单从中间省略文字，保留文件名末尾。
如需关闭标题同步，可在 `~/.vimrc.before` 中设置 `let g:jvide_terminal_title = 0`。

从 tmux、screen、Zellij 或编辑器内嵌终端直接运行 `forge --terminal`，
新开的本地交互式 shell 会移除外层终端的会话标记。JVide 可以直接同步新窗标题和明暗。
SSH 会话、显式命令和为子进程单独指定的环境变量保持原样。

JVide 标签显示当前文件名和状态标记。`[+]` 表示当前文件有未保存的修改。
当前文件未修改时，若其他可公开显示的本地文件有修改，标题会显示 `[*]`。
这两种标记都未显示时，`JVide [RO] · main.rs` 表示 Vim 为当前文件设置了
`readonly` 或 `nomodifiable`。在 `~/.vimrc.before` 中设置
`let g:jvide_terminal_title_readonly = 0` 可隐藏 `[RO]`，设置
`let g:jvide_terminal_title_others = 0` 可隐藏星号。

在当前 quickfix 列表和当前窗口的位置列表中，若已导入的终端诊断包含当前文件的
错误，标签显示 `E`，只有警告时显示 `W`。例如，开始修改 `JVide [E] · main.rs`
后，标记变为 `[E+]`，只有其他文件尚未保存时显示 `[E*]`。警告对应 `[W+]` 和
`[W*]`。保存文件会保留已导入的报错。显示 `[RO]` 时优先保留只读标记。
在 `~/.vimrc.before` 中设置 `let g:jvide_terminal_title_diagnostics = 0` 可隐藏诊断字母。

顶部或侧栏标签较窄时，会尽量保留文件名开头和扩展名，例如 `[RO] 订单….rs`。
空间更少时，`[E+]` 会缩成 `E+`，文件名优先显示开头。只够放一个符号时保留 `+` 或 `*`。
拉宽标签会恢复完整标题。悬停在自动标题上可查看完整的公开标题和标记含义。
搜索和屏幕阅读器始终使用完整的公开标题。

JVide 自动标题的标记下方会显示一条短线。红色表示错误，琥珀色表示警告，
编辑时仍保留诊断颜色。只有未保存的修改时短线为蓝色，包括 `[SH*]`。短线会随标签文字的明暗调整，
屏幕阅读器也能读到标记说明。手动命名或隐藏标题后，短线和说明会一同消失。

Forge 会复核 JVide 自动标题。收到以点开头的文件名、`id_ed25519` 等凭据名或 `client.pem` 等密钥文件名时，只显示 `JVide`。如果传来的文件名带有目录、不可见格式字符或超过 48 个 Unicode 字符，也会隐藏文件名和状态标记。普通 Shell 标题和手动命名保持原样。

启动本地交互式 Shell 时，Forge 根据窗格背景色把 `JTERM_JVIDE_BACKGROUND`
设为 `light` 或 `dark`。JVide 启动时据此选择明暗。若要固定背景，可在
`~/.vimrc.before` 中设置 `let g:vimrc_background = 'dark'` 或 `set background=light`。
使用默认 Spacemacs 配色时，支持 `v:termosc` 和 `TermResponseAll` 的新版 Vim
会在启动和重新聚焦时通过 OSC 11 核对背景明暗。使用较早版本时，切换主题后
新建 Shell 即可获得更新的背景提示。

从本地代码窗口按 `Space vt` 可另开一个位于项目根目录的 Forge 窗口。
用 `:JVideTerminal! forge` 可直接进入当前文件所在的目录。
按 `Space vT`（`:JVideTerminals`）可选择宿主。用 Tab 切换这两个目录，
按回车打开 Shell 或按 Esc 继续编辑。按 `s` 可直接在当前 Vim 中打开本地
Shell，按 `F8` 隐藏或恢复这个 Shell。

内嵌 Shell 可见时，标签显示 `JVide [SH]`。有可公开显示的本地文件尚未保存时，
显示 `JVide [SH*]`。窄标签会缩成 `SH` 或 `SH*`，再缩成 `S` 或 `S*`，只够放一个
字符时优先保留星号。悬停可查看完整标题和说明。标题不携带命令、路径或别名，
标记后附有额外文字时，Forge 只显示 `JVide`。隐藏 Shell 后恢复编辑器标题。
要隐藏这两种 Shell 标记，在 `~/.vimrc.before` 中设置 `let g:jvide_terminal_title_shell = 0`。
关闭 `g:jvide_terminal_title_others` 也会隐藏星号。

直连终端开启鼠标且标题空间足够时，可点内嵌 Shell 的「导入报错」将结果放入诊断列表。
点列表下方的「原终端」可回到产生报错的原进程，点「刷新」可重新读取输出。
在 JVide 诊断列表中按 `s` 也可回到原进程。从源码窗口按 `Space vj` 回到
原终端，按 `Space vg` 刷新，按 `Space vx` 清除导入的 quickfix 报错。
要操作当前窗口的位置列表，改用 `Space vJ`、`Space vG`、`Space vX`。

恢复会话时，各本地窗格保留关闭前的模式，包括分屏中的每一侧。修改新标签的默认模式后，
已有窗格仍按原模式恢复。启动时指定 `forge --mode shell` 可覆盖本窗口的模式，包括恢复的
本地窗格，已保存的默认设置保持不变。加上 `--no-restore` 可启动空白会话。
再次点击顶栏中已选中的模式，焦点会回到原终端。

**Duplicate tab** 和标签右键菜单的 **Duplicate** 会按来源标签中活动窗格的模式，
用可用的本地工作目录新建独立 Shell。自定义标题和隐藏标题设置会保留，
原标签的命令、远程连接和会话 ID 不会复制。固定标签始终排在普通标签前，
新建标签、将分屏移到新标签以及左右移动标签时均保留这一顺序。
拖动标签合并为分屏时，任一标签隐藏了标题，合并后的标签和各窗格标题栏都会隐藏详情。
可通过 **Show Title Details** 恢复显示。

按 `Ctrl+Shift+L` 后，可以组合多个条件，再输入标题中的文字。例如 `panes:2+ -is:active build` 会查找标题包含 build、至少有两个窗格的其他标签。只剩一个匹配标签时，按 `Enter` 切到它的活动窗格。

- `panes:2`、`panes:2+` 和 `panes:2-4` 分别表示恰好两个、至少两个、两个至四个窗格。放大窗格时仍按完整布局计数。
- `is:pinned`、`is:marked`、`is:split`、`is:private`、`is:active` 分别匹配置顶、标记、分屏、私密标题和当前标签。`is:current` 与 `is:active` 等效。加前导 `-` 可排除条件。
- 中文可写 `状态：置顶 -状态：标记 窗格数：2+`。用 `title:is:split` 或 `标题：is:split` 查找字面标题。私密标签只匹配公开的 Private 标签文字。无效条件不会触发跳转。

循环、数字和最近标签快捷键会忽略当前标签条件，保留其余筛选，方便从当前标签切到别处。切换后，筛选列表会随新的活动标签更新。

在标签栏按住 Ctrl 单击可切换选择，按住 Shift 单击可选择范围。
范围只包含可见标签。筛选或标题更新使标签隐藏时，它会退出多选，以免批量关闭时误关。
用 `Ctrl+Tab`、`Ctrl+Shift+Tab`、`Ctrl+PageDown`、`Ctrl+PageUp` 或 `Ctrl+1`…`Ctrl+9`
切换标签时按筛选后的顺序导航，当前标签条件除外。

按 `Ctrl+Alt+P` 在最近使用的两个标签之间往返，也可从命令面板运行 **Switch to last used tab**。
固定、重排和分屏不改变访问顺序。拖动悬停只预览目标，取消后回到原标签，预览不计作访问。
已关闭或暂时隐藏的标签会被跳过。没有其他访问过的可见标签时，按键不会切换标签或写入终端。
访问记录只保留在当前窗口。可在 `[keybindings]` 中改绑 `switch_to_last_used_tab` 或设为 `false`。
若配置已把 `Ctrl+Alt+P` 绑定给其他操作，原绑定优先。

Linux 发行包的普通 Shell、Block、Chat 和 Unified 窗格使用共享终端。
每个窗格保留自己的 PTY、视图和输入法状态。Flatpak 的宿主 Shell 通过共享的宿主接入路径启动。
旧控件用于独立差分测试。

左右侧栏的分隔条均可拖动调整宽度，松手后自动保存。窗口变窄、侧栏隐藏或
右侧栏转为抽屉时保留原宽度，恢复空间后还原。右侧抽屉的左缘也可拖动；
可使用 F8 聚焦普通分隔条、方向键调整、Enter 保留或 Escape 取消。

右键菜单、Tools、编辑器弹出面板、命令面板和设置窗口沿用主工作区的深蓝
界面配色、圆角及键盘焦点样式，菜单文字随界面字号缩放。终端主题仅调整终端内容，
不会把这些菜单切换成另一套桌面主题；不可用操作保持灰化。

默认配置路径为 `~/.config/forge/config.toml`。从完整示例开始：

```bash
forge --init-config
forge --check-config
```

也可使用独立配置：

```bash
forge --config ~/my-forge.toml
forge --check-config ~/my-forge.toml
```

常用启动覆盖不会修改配置：

```bash
forge ~/project
forge --mode block --no-restore
forge --mode chat --no-restore
forge -d /tmp --execute bash -lc 'printf "hello\\n"'
forge --safe-mode
```

`--safe-mode` 不读取指定或默认配置，也不采用 `FORGE_*` 外观/行为覆盖；它使用内置终端主题与默认快捷键，并禁用配置重载、恢复、持久化、远程主机、历史、仓库探测、AI/Agent 与 Notebook 执行，适合排查损坏配置或启动环境。

在 Forge 中按 `Ctrl+Shift+P`，搜索“已保存窗口”或 `Saved windows`。按保存时间或编号选择快照，
点击 **Inspect** 检查标签、窗格和对话状态。有多个标签时，可在 **Start on** 中指定打开后先显示哪个标签。
如果快照中有分屏，展开 **Start on** 即可对比各标签的分屏缩略图。选中一项后，左侧预览随之更新。
示意图保留分屏方向和嵌套关系，尺寸按窗格数分配。
标题栏的 **Copy window ID** 可复制完整编号。刷新会保留仍然可用的编号，并要求重新检查。
点击 **Open in New Window** 在独立窗口恢复。其他标签和当前工作区都会保留。

在命令行中，先用 `forge --list-windows` 查看编号、保存时间和大小。
用 `forge --inspect-window ID` 检查可恢复的标签、窗格数与对话状态。检查保留原快照，输出不含目录、命令或对话正文。
文本输出用 `columns` 表示左右分屏，`rows` 表示上下分屏。例如 `columns(pane, rows(pane, pane))` 表示左侧一个窗格，右侧上下各一个。
确认后运行 `forge --restore-window ID`。若该快照已被另一个进程领取，Forge 会报告失败并保留其余快照。
例如，要在恢复后先显示检查结果中的第 2 个标签，运行 `forge --restore-window ID --restore-tab 2`。
指定的标签不存在时，Forge 会保留快照并退出。

诊断命令均可在没有图形显示的 SSH/CI 环境运行：

```bash
forge --help
forge --list-windows --json # 按保存时间列出可选择的窗口快照
forge --list-windows --ids  # 仅输出编号，每行一个，最近保存的排在前面
forge --inspect-window ID --json # 用上一步的编号只读检查一个窗口
forge --inspect-window ID --json --layouts # 额外返回每个标签的匿名分屏结构
forge --doctor --json       # 同时报告 ready / active 会话快照数量
forge --check-config --json
forge --config-path
forge --restore-config-backup
forge --print-default-config
forge --shell-integration bash
forge --generate-completion zsh
forge-support-bundle ~/Desktop
```

`--doctor` 除配置语义和运行时依赖外，还检查配置权限、有效轮换备份、写锁、AI provider/密钥存在性、workflow 搜索位置、欢迎 Notebook、历史和 SSH 就绪度；不会发起网络请求。support bundle 使用额外的脱敏诊断模式，只收集权限/大小、计数、非敏感系统特征和选定环境变量的“存在/不存在”，不包含配置、命令/输出、会话内容、密钥、主机名或本地路径。分享前仍应逐项检查归档内容。

配置文件保存后会自动热重载；`Ctrl+Shift+R` 可手动重载。应用内保存会先验证 TOML 与语义、获取进程锁并检查磁盘 revision，再以 `0600` 临时文件同步、原子替换并轮换两份有效备份；冲突、锁超时、无效内容或 I/O 错误会显示原生提示，且不会覆盖磁盘。`--restore-config-backup` 可恢复最近的有效备份。

远程连接在最终 argv、重连、会话恢复和 remote Files probe 边界都会重跑同一个
应用级 gate（字段/总 argv 字节预算、视觉欺骗字符、目标语义与结构化 OpenSSH
选项）。`ssh_args` 可以使用 `-p 22`、`-o Name=value` 等选项，但不能塞入第二个
destination 或提前的 `--`。最多前 128 个 profile 可执行；索引越界或运行态被改坏的
profile 只显示安全有界诊断，不会 spawn。

Files 侧边栏的位置选择器可直接浏览 `Local`、`ssh: …` 与 `docker: …`；旁边的
终端按钮把“浏览”接到“进入”：本地在当前树根新开标签，远端通过同一受管 profile
建立 SSH/Docker 会话（由远端 shell 决定默认目录）。远端 home 探测在后台进行，失败
会保留此前已提交的位置、树、选择与历史。热重载或设置改动会按完整 profile 身份重映射
位置和剪贴板；不能证明仍是同一目标时会先验证安全的 Local 目标，绝不会把旧路径静默
指向另一台主机或容器。
文件树默认隐藏点文件，标题区的眼睛按钮可直接切换；它只重新过滤已加载的 GTK 模型，
不会扫描磁盘、改变远端身份或丢失展开状态，并可与名称过滤同时使用。
远端目录的展开、手动刷新和文件操作后刷新共享逐目录的 latest-wins revision；同一路径
有多个慢请求重叠时，新 revision 会主动取消并从队列物理移除旧扫描；已运行的 SSH/Docker
`list` 通过进程组 watchdog 终止。扫描由固定 8 个 worker 和最多 64 个排队任务承载，不会
按请求无限创建线程；root 导航、手动刷新、惰性展开使用带权优先队列，导航优先且每轮仍给
惰性展开服务机会。调度器还按完整 filesystem authority 公平轮询；全局最多 8 个扫描、每个
远端最多 2 个运行中扫描和 16 个 pending，某台慢主机不能独占 worker 或填满全局队列。全局
64 项已满时，新 authority 的首个 root/手动交互可从最拥挤的其他 authority 腾出一项（优先
惰性任务）；其余请求显示可重试的背压状态。文件变更也由固定 4 个 worker 与 32 项有界队列执行，不再
为每个菜单操作创建线程。只有最新结果能发布。右键目录会刷新该目录而不是整棵树根；即使目录已折叠，只要
子树曾物化，文件操作仍会精确刷新其缓存。刷新继续原位合并条目，网络失败不会清空已经显示
的内容或折叠仍然存在的子树；消失或改型的目录会同步退休其后代扫描、快照和缓存。
远端 `list` 探针由客户端传入 4097 条硬上限，在远端达到上限即停止输出；多出的第 4097
条只作为“目录已截断”证据，界面最多保留 4096 条，根目录与手动刷新会明确提示。wire
parser 仅接纳合法 UTF-8 basename，跳过重复/碰撞路径；符号链接（包括指向目录的链接）
始终不可展开。
初次展开会在树内显示 `Loading…`；已有内容重验时显示 `Refreshing…`，仍可继续查看 last-good
条目。失败会在同一目录内变成 `Error: …` 和可聚焦的 `Retry` 按钮（带辅助技术标签），
而不是把远端目录伪装成空目录。最近一次成功快照的完成时间会显示为相对年龄；UI 只展示
稳定的错误类别，不回显可能含主机、参数或凭据的 SSH/probe 诊断，所有标签按 UTF-8 边界
截断并替换控制/欺骗字符。失败会按临时/持久类别施加最长 30 秒的逐目录冷却，自动 TTL 与
普通刷新遵守冷却，树内显式 `Retry` 只旁路一次。远端成功快照满 5 分钟后仍继续可用；Files
可见时每 30 秒最多后台重验 4 个可见且已物化的过期目录，pending revision 自动合并。
焦点位于 Files 文件树时，裸 `F5` 刷新当前树根；`Alt+Up`、
`Alt+Home`、`Alt+Right` 分别进入父目录、当前文件系统 home、选中的目录，标题栏也提供 Up
和 Home 按钮，右键目录可选 Open Folder。普通 Home/方向键仍由列表导航；终端获得焦点时
这些按键完全不会被文件树截获，其他带修饰 F5 也继续传播。远端 home 必须是绝对且严格
UTF-8 的路径，且 Home 探测冻结启动时的 filesystem authority；配置热重载复用同一数字索引时，
旧主机的晚到结果直接失效，不能作为新主机的路径继续扫描。重新选择当前已提交位置会显式取消
尚在解析 Home 或扫描的另一位置。
刷新对账还会移除已消失条目的选择、清除拖放 hover，并拒绝菜单或确认框里仍引用旧 row
的延迟操作；新建或重命名成功后，下一次成功对账会恢复到新路径的选择。文件操作即使返回
连接类失败也会精确重验受影响父目录，因为远端可能已在断线前提交，避免把回收后的 GTK 行
或过期远端路径用于下一次动作。

树根导航使用独立 nonce 事务：新目标的 listing 成功后才一起提交 location、execution overlay、
root、rows、selection 与 history；失败、被取消或乱序的结果只恢复标题和位置选择器，旧树保持
完全可用。标题栏提供 Back/Forward（分支导航会清空 Forward），每边最多保留 64 个已提交目标；
Up、Home、Open Folder、终端 cwd 自动跟随与 profile 重映射都复用同一提交边界。点击路径标题
会打开安全的绝对路径输入与祖先面包屑；长目录名在中间省略以保留操作按钮，悬停可查看完整显示名称，点击仍使用原始完整路径。目录层级较深时，祖先列表可在窗口内滚动，路径输入与 Open/Cancel 保持可见，键盘聚焦会显示对应祖先按钮。输入在 4096 字节内做 POSIX 词法规范化，并拒绝相对路径、
越过 `/`、控制字符和视觉欺骗字符。扫描日志分别记录 queue/list/reconcile 延迟、入队深度和
对账增删量；活跃子树由 GTK 保持稳定对象身份，旁路注册表使用弱引用，已回收子树不会被缓存永久钉住。
配置重排会按完整 profile 重映射历史；无法证明的历史点直接丢弃。若数字索引已指向另一 profile，
保留的旧快照会明确进入只读 unavailable 状态，扫描、文件变更和“打开终端”均不会把旧路径发给新目标。

在任一 Block、Unified 或 VTE 标签中启动交互式 `ssh user@host -p port` 时，Forge
也会通过 `jterm_core::process::observed_ssh_command` 从操作系统报告的真实前台进程树
识别目标（包括来源验证通过的 jsh SSH 升级 launcher）；不会解析提示符、OSC 命令文本
或重新解释 shell 字符串。唯一匹配的已保存 profile 优先，否则使用带 `temporary` 标记的
内存目标。远端 home 探测成功前保留现有文件树；成功且标签、SSH 进程、配置身份和用户
导航/文件操作 generation 均未变化时才自动展开 Files。显式或 jsh 派生的 ControlPath
只保存在扫描、操作、剪贴板和传输的执行快照中，不参与 profile 身份；saved/temporary
表示同一目标时粘贴也不会误走本地 relay。失败提供会重新检查实时进程的重试，SSH 退出
不会强制切回 Local。temporary 位置的终端按钮启动普通交互式 SSH，不假定远端装有
jsh。超长 DSW 等 endpoint 会在选择器中安全地中间省略、保留可辨识的用户/主机前后缀，
悬停仍可查看完整目标。带远端命令或无法安全复用的 SSH 选项会明确拒绝自动跟随，并可
转到 profile 选择器。

日志支持普通级别和标准 target 指令，并输出进程内相对时间、级别与模块名：

```bash
FORGE_LOG=debug forge
RUST_LOG='warn,forge=debug,forge::state=trace' forge
```

`FORGE_LOG` 优先于 `RUST_LOG`；未知指令会被忽略，默认级别保持 `warn`。

CLI 补全可按需加载，支持 bash、zsh、fish 和 PowerShell，不需要额外运行时依赖：

```bash
# bash
source <(forge --generate-completion bash)

# zsh（已启用补全时可跳过初始化）
(( $+functions[compdef] )) || { autoload -Uz compinit && compinit; }
source <(forge --generate-completion zsh)

# fish
forge --generate-completion fish | source

# PowerShell
forge --generate-completion pwsh | Out-String | Invoke-Expression
```

加载后，输入 `forge --inspect-window ` 或 `forge --restore-window ` 再按 `Tab` 可补全已保存的窗口编号。
也可以输入编号前几位，或使用 `--inspect-window=` 这种写法。补全只读取窗口清单，不会领取快照。
脚本可直接使用 `forge --list-windows --ids`。没有可用窗口时输出为空，清单读取失败时退出码为 1。
`--ids` 与 `--json` 不能同时使用。

Block 模式可通过 `finished_block_viewport_rows` 调整长块出现顶部/底部导航控件的行数阈值；`block_compact = true` 可启用更接近 anvil/Warp 的紧凑块间距。两项配置均保持 GTK4 原生实现，不增加运行时依赖。

底部状态栏的长路径和 Git 信息会按可用宽度在中间省略，避免把窗口撑得过宽；悬停可查看完整状态文本，网格、退出状态和标签计数保持正常显示。

### 安装与更新 jsh

forge 优先使用配套 shell [`jsh`](https://github.com/beamiter/jsh)，找不到时才退回 bash。
命令面板中的 **Install or update jsh** 会在一个独立标签页里运行安装脚本：标签页本身就是进度界面，
可以 Ctrl+C 中断，脚本结束后等待 Enter 再关闭，失败原因不会一闪而过。

安装脚本来自 jsh 仓库并内嵌在二进制里，因此一台从未装过 jsh 的机器也能引导；校验和验证、
`rename(2)` 原子替换（**运行中的 shell 不受影响，新标签页才使用新版本**）、旧二进制回滚副本，
以及 `PATH` 上的 `jsh` 其实是同名的其他程序时的提示，全部由脚本统一处理。

缺少 jsh 或有新版本时，顶栏下方出现一条可忽略的提示条。检查在后台线程进行，从不自动安装：

```toml
jsh_update_check = "daily"    # "startup" 每次启动联网；"daily" 复用缓存；"never" 关闭
```

`daily` 复用安装脚本自己的缓存（`~/.cache/jsh/update-check.json`），同机同时开着多个 jterm 也只产生一次网络请求。
检查失败（离线等）时提示条保持隐藏，只写日志。

## 核心快捷键

| 功能 | 快捷键 |
|---|---|
| 新建 / 关闭 | `Ctrl+Shift+T` / `Ctrl+Shift+W` |
| 下一个 / 上一个标签 | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| 切回上次使用的标签 | `Ctrl+Alt+P` |
| 标签 1–8 / 最后一个 | `Ctrl+1`…`Ctrl+8` / `Ctrl+9` |
| 搜索 / 命令面板 | `Ctrl+Shift+F` / `Ctrl+Shift+P` |
| 快速提取与复制（Quick Select） | `Ctrl+Shift+Space` |
| 左右 / 上下分屏 | `Ctrl+Shift+E` / `Ctrl+Shift+D` |
| 聚焦 / 调整 Pane | `Ctrl+Alt+方向键` / `Ctrl+Alt+Shift+方向键` |
| 复制 / 粘贴 | `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| 配置 / 重载 | `Ctrl+Shift+O` / `Ctrl+Shift+R` |
| SSH 主机选择 | `Ctrl+Shift+S` |
| Block 历史 / 跨块搜索 | `Ctrl+Shift+H` / `Ctrl+Shift+G` |
| workflow / 只看失败卡片 / 显示全部卡片 | `Ctrl+Shift+M` / `Ctrl+Shift+X` / `Ctrl+Shift+N` |
| 全选 / 回填 / 清空 Block | `Ctrl+Shift+A` / `Ctrl+Shift+I` / `Ctrl+Shift+K` |
| 回填 / 重跑选中块 | `Enter` / `Ctrl+Enter` |
| 删除选中块 | `Delete` |
| Block 过滤 / 书签 / 标签栏位置 | `Alt+Shift+F` / `Ctrl+Shift+B` / `Ctrl+Alt+B` |
| AI 面板 / 询问选中块 | `Ctrl+Alt+Shift+A` / `Ctrl+Shift+Q` |
| Shell Agent（Block） | `Ctrl+Alt+G` |
| Agent 任务面板（需 `agent_tasks_enabled`） | `Ctrl+Alt+Shift+T` |
| 字号增 / 减 / 复位 | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |

Tasks 面板显示当前可见数与搜索匹配数，各状态按钮也显示当前搜索下的任务数量；在搜索框按 **Enter** 打开首个匹配任务。
**Clear filters** 清除搜索和状态筛选；
当前任务被筛选隐藏时，**Show selected task** 恢复它的详情并保留原选择。
任务卡的 **Agent terminal** 与 **Validation output** 可返回已有终端或验证输出，
包括其他标签页中的分屏。
失败和等待处理的任务会在列表中显示原因预览，悬停可查看有界完整说明。

显式关闭 Shared Eva 后，本地 ASCII 生命体默认开启，会响应命令与 Agent 状态；设为 `ascii_organism_enabled = false` 可关闭。
关闭期间的 Agent 活动不会改变它的生命状态，也不会在重新开启时补发反应。

每个 GUI 只有一个生命体。切换 block、分屏或标签页时，原来的身体先隐藏，再由当前本地窗格接管；
常驻的 organism 卡片已移除，滚动阅读时的小头像与活跃区域身体互斥，非焦点 VTE 分屏整行隐去，保留原有尺寸以避免终端重排。
生命状态、环境习惯、问候冷却和聊天语气在窗口内共享；Static 仍保留同一个静态身体。
**Inspect ASCII companion** 以文字显示状态，并提供 **Say hello / Keep me company / Tell a story / Take a break**。
回复来自本地编写的短对话和轮换故事，使用面板打开时的活动快照，不执行命令、不调用 Agent。

可在该面板开启 **Gentle break reminders**；持久配置 `ascii_organism_care_enabled` 默认 `false`。
累计前台近期有人类输入的工作时间后，伴侣只在空闲安全时通过普通 toast 轻声提醒喝水、活动或远眺；
**Later** 延后 20 分钟，**Take a break** 重置本次工作计时。后台窗格、输入中、运行命令、全屏程序或模态对话框期间不提醒。
Static 模式只限制动画，仍支持用户明确开启的文字提醒。

按 `Ctrl+Shift+P` 打开命令面板，输入 `查找文本`、`跨块搜索`、`命令历史` 或 `快速提取`，
再按 `Enter` 执行排在首位的可用命令。分屏时输入 `左右分屏` 或 `上下分屏` 即可指定布局。
完整短语中可以夹入半角或全角空格，例如 `左右　分屏`。

### 快速提取与复制

Quick Select 中按 `Alt+D` 复制当前筛选中的文件父目录，同一目录只出现一次。有标记时只复制当前筛选内已标记项的父目录。`Page Up` / `Page Down` 按窗口中实际分配的行高度翻页，`Ctrl+Home` / `Ctrl+End` 跳到首尾，`Ctrl+P` / `Ctrl+N` 移动上一项或下一项。输入法候选期间这些操作不会复制内容。

按 `Ctrl+Shift+Space` 打开 **Quick Select**，也可按 `Ctrl+Shift+P`，搜索 `Quick Select` 后按 `Enter`。
按 `Ctrl+F1` 或点键盘图标查看快捷键，按 `Page Down` 向下翻页，按 `Esc` 回到筛选框。
按 `F1` 或点击标题栏的 **＋** 打开筛选示例。选择一项会在查询末尾追加条件，
并选中冒号后的值，直接打字即可替换。按 `Esc` 可收起菜单，继续编辑原来的查询。

从当前窗格复制路径、链接、网络地址、哈希或 UUID 时，输入关键词或类型名（`path`、`url`、`address`、`hash`、`uuid`）
进行筛选。用 ↑/↓ 或 Page Up/Down 移动，`Enter` 复制选中项，`Alt+1` 至 `Alt+9` 直接复制
筛选后的前九项之一。`Esc` 取消。

按 `Insert` 或点击行首复选框可勾选或取消勾选单项。按 `F2` 或点击标题栏的 **Mark all matches**
勾选全部匹配项。修改筛选后再按 `F2` 可追加勾选，先前隐藏的勾选项也会保留。
按 `Ctrl+F2` 只取消当前匹配项的勾选。例如先勾选一批网址，再筛选 `host:dev.example.org`
并按 `Ctrl+F2`，就能从这批网址里去掉开发主机的链接。
按 `Ctrl+Shift+F2` 反选当前匹配项。已勾选的会取消勾选，未勾选的会被勾选，隐藏项保持原状。
使用鼠标或触屏时，点 **Mark all matches** 旁的下拉箭头，选择 **Invert matches** 反选或 **Unmark matches** 取消勾选当前匹配项。
按 `Ctrl+F3` 或选择 **Keep visible marks**，只保留当前筛选中的勾选项。可见项和隐藏项中都有勾选时才会生效。
例如状态栏显示 `1/3 marked` 时，按 `Ctrl+F3` 会保留可见的 1 项，取消隐藏的 2 项。按 `F4` 可一次恢复这 2 项。
按 `Shift+F2` 或点击 **Clear all marks** 可取消全部勾选，包括隐藏项。`F5` 刷新快照时也会清空勾选。

`Ctrl+Enter` 按列表顺序逐行复制，`Shift+Enter` 复制为 JSON 数组。未勾选时两者都复制
全部匹配项。勾选后，两者只复制当前可见的勾选项。例如 `1/3 marked` 表示勾选的 3 项中
只有 1 项符合当前筛选。若所有勾选项都被隐藏，批量复制会暂停。

按 `Ctrl+Shift+Enter`，或在同一菜单选择 **Copy paths**，可从这批结果中逐行复制去重后的文件路径。
例如 `src/main.rs:8:2` 和 `src/main.rs#L42` 只复制一次 `src/main.rs`。路径保留原始大小写和首次出现的顺序，
网址等其他项目会被跳过。没有路径时，剪贴板保持原样。

用 `has:space` 或 `有：空格` 找出含空格的路径，用 `has:absolute` 或 `有：绝对路径` 匹配以 `/` 开头的路径、带根目录的 Windows 盘符路径和 UNC 路径。它们只检查提取到的拼写，不展开 `~`，也不访问文件。条件可组合或用减号排除。例如 `has:absolute has:space ext:rs` 只看绝对路径中带空格的 Rust 文件。

按 `Alt+A` 或选择 **Copy args**（紧凑布局为 **Args**），将路径复制成 POSIX Shell 参数。未勾选时复制全部匹配路径。有勾选时只复制当前可见的勾选路径。若所有勾选都已隐藏，剪贴板保持不变。
有效行列号会被去掉，路径按原始拼写和结果顺序去重，每个参数单独引用，空格、单引号、美元符号和通配符都保留为字面内容。
例如 `"src/My File.rs:7" src/lib.rs:4` 会得到 `'src/My File.rs' 'src/lib.rs'`。操作只复制，不会回填或执行命令。
如果路径以 `-` 开头且目标命令支持，请在参数前自行添加 `--`。已有 `Alt+A` 绑定时仍可使用按钮。

选择 **Copy directories** 可逐行复制这批路径的父目录，按首次出现的顺序去重。
例如 `src/main.rs:8` 和 `src/lib.rs#L42` 只会复制一次 `src`。
没有写明父目录的文件名和网址会被跳过。没有可复制的目录时，菜单项变灰，剪贴板保持原样。

按 `Alt+N` 或选择 **Copy file names** 可只复制文件名。有勾选时，仅复制当前可见的勾选项。
例如 `src/main.rs:8` 和 `tests/main.rs#L42` 会合并为一行 `main.rs`。
拼写和大小写保持不变，网址、根目录和以分隔符结尾的路径会被跳过。

按 `F3` 或在下拉菜单中选择 **Show marked**，就能按快照顺序查看并复制所有勾选项，包括被筛选隐藏的项目。
再次按 `F3` 或选择 **Back to filter** 可返回原筛选和选中行。
编辑筛选词会退出查看并选中第一条匹配项，已有勾选保留。换成匹配项相同的筛选词时，
隐藏的勾选项不会短暂出现或加入批量复制。
在此视图中取消最后一项勾选后，列表会保持为空，批量复制也会停用。

按 `Insert` 勾选起点，移到终点后按 `Shift+F3`，即可勾选两端之间的可见项。
也可以在下拉菜单中选择 **Mark range**。这次范围勾选可以一步撤销。

按 `F4` 撤销上一次勾选变更，按 `Shift+F4` 重做，也可在下拉菜单中选择 **Undo marks** 或 **Redo marks**。
每个快照最多保留 32 步，批量勾选、反选或清空各算一步。切换筛选后仍能恢复隐藏项的勾选，筛选词保持不变。
筛选条件无效或正在用输入法选字时，撤销和重做暂停。撤销后再改变勾选会清除可重做的步骤。
按 `F5` 刷新或关闭 Quick Select 会清空勾选记录。

筛选词合计最多 2,048 个字符。粘贴超长文本时会显示 `Filter too long` 并暂停复制，
请缩短内容并核对最后一个条件是否完整。

空格分隔的关键词可按任意顺序输入。用 `type:` 精确限定类型，例如 `type:path src .rs`
只显示同时包含 `src` 和 `.rs` 的路径。文件行号链接（如 `lib.rs#L7-L9`）和
`sandbox:/mnt/data/…` 路径会按原文复制。
输入 `类型：路径，网址 src` 或 `type:path,url src` 可同时查找含 `src` 的路径和网址。
类型可写成路径、网址（链接）、地址、哈希或标识符（UUID）。用逗号或顿号分隔，不加空格。
在类型条件前加 `-` 可排除一组类型，例如 `-类型：地址、哈希`。多个条件须同时满足。
类型拼错或留空时会显示 `Invalid type`，此时单项和批量复制均不可用。

按 `F1` 选择 **Scheme** 可插入 `scheme:https`。用 `scheme:https,wss` 或 `协议：https、ssh`
匹配多个协议。筛选只检查网址开头 `://` 前的协议名，忽略大小写，复制时保留原文。
例如 `scheme:https host:api.example.org port:443` 只选该主机明确写出端口 443 的 HTTPS 链接。
用 `type:url -scheme:http,ws` 排除 HTTP 和 WS 链接。单用 `-scheme:http,ws` 会保留路径等非网址条目。
支持 `http`、`https`、`ws`、`wss`、`ssh`、`git`、`git+ssh`、`ftp`、`sftp` 和 `file`。
协议名留空、带上 `://` 或不在列表中时会显示 `Invalid scheme` 并暂停复制。

用 `host:example.org` 精确匹配网址中的主机，或用 `主机：*.example.org` 匹配任意层级的
子域名。要同时包含主域名和子域名，输入 `host:example.org,*.example.org`。
例如 `type:url host:*.example.org -host:dev.example.org` 可排除指定子域名。
单独使用 `-host:` 条件时，只会排除已识别出对应主机的条目。
主机名忽略大小写，使用 ASCII 域名（国际化域名请使用 Punycode）。用户名、端口、路径和查询参数不参与匹配。
也支持 `host:localhost,127.0.0.1,::1`，可筛选网址和已识别的独立地址。
筛选值不带端口，复制时保留完整原文。条件有误时显示 `Invalid host` 并暂停复制。

用 `host:*.example.org port:443,8000-8099` 限定子域名和端口。端口范围包含两端，
可用 `端口：22、443` 或 `-port:8080`。只匹配网址和网络地址中明确写出的端口，
例如 `port:443` 会选中 `https://example.org:443/`，跳过 `https://example.org/`。
端口须为 0 至 65535 的十进制整数。条件有误时显示 `Invalid port` 并暂停复制。

用 `来源：屏幕`（`source:grid`）只看打开时显示的终端网格。用 `来源：历史`
（`source:history`）只看来自已完成命令输出的条目。相同内容优先保留屏幕上的一份。
例如 `source:history ext:rs 行号：8` 只显示历史输出中涉及第 8 行的 Rust 文件。
`-来源：历史` 可排除历史输出。来源为空或拼错时会暂停复制。

复制带空格的路径时，屏幕上的 `“./本月 报告.pdf”` 会保留为一个候选项。
搜索 `类型：路径 “本月 报告”` 要求文字连续出现，空格数量也须一致。
可用英文双引号、中文双引号、`「」` 或 `『』`，多个条件用空格隔开。
引号内只匹配待复制的内容。引号未闭合或内容为空时，界面会显示 `Invalid phrase` 并暂停复制。
在起引号前紧贴 `-` 可排除连续文字。例如 `ext:rs -"generated" -“临时 文件”` 会排除含这两段文字中任一段的路径。
按 `F1` 选择 **Exclude text** 可插入示例。`-v` 和 `--release` 这类普通搜索词仍按原文匹配。

用 `后缀：rs、md` 或 `ext:rs,md` 按路径和网址中的文件名筛选，支持 `.rs` 和 `tar.gz` 等写法。
输入 `类型：路径 ext:rs -后缀：test.rs` 可排除以 `.test.rs` 结尾的文件。
筛选忽略行列号、网址参数和片段，复制仍保留原文。`.env` 这类只有前导点的文件名没有后缀。
可用 `扩展名` 代替 `后缀`。后缀列表留空、多写逗号或使用 `*.rs` 等通配符时会暂停复制。

如果编译器输出 `Program.cs(8,3): error`，可用 `文件名：Program.cs` 或 `后缀：cs`
筛选，复制结果会保留行列号 `Program.cs(8,3)`。同目录的裸文件名需要在位置后带冒号，
以免选中普通函数调用。也支持 `C:/src/Main.cpp(42)` 和 `\\server\share\Main.cpp`。
含空格的 Windows 绝对路径可在诊断行开头直接识别，例如
`C:\My Project\Main.cpp(42): error`。在其他位置请用引号括住完整路径。

报错路径中的空格会保留。例如，对于 `File "/work/我的项目/main.py", line 14`，
输入 `ext:py line:14` 可复制 `/work/我的项目/main.py:14`。对于
`at parse (/work/a b.ts:14:2)`，输入 `行号：14 列号：2` 可复制 `/work/a b.ts:14:2`。
也支持 Rust 的源码箭头、Java 和 Go 调用栈、.NET 源文件行号，以及带引号的编译器路径。
用 `name:` 筛选文件名时，按键表情 `*️⃣` 按原文匹配，普通星号 `*` 才是通配符。

对于 `src/lib.rs:8:2:let value = 1;` 这样的搜索结果，快速选择会提取
`src/lib.rs:8:2`，并继续扫描后面的内容。也支持 `rg -n` 不带列号的输出。
位置须在行首，路径需带目录和扩展名，且不加引号。
例如，`net/config.ini:16:192.0.2.7:8080` 可分别用 `line:16` 选中文件位置、用
`type:address` 选中地址和端口。

用 `行号：8` 或 `line:8` 可找到 `src/lib.rs:8:2`、`Program.cs(8,3)`，
以及覆盖第 8 行的文件链接，如 `README.md#L7-L12`。
输入 `后缀：rs 行号：7、12-20 -行号：15`，可筛出第 7 行或与第 12 至 20 行有交集的
Rust 文件位置，同时排除覆盖第 15 行的结果。行号须为正整数，列号、端口和网址参数不参与匹配。
区间未写完或起止颠倒时会暂停复制。

用 `dir:src/ui` 按完整、连续的目录名筛选。它能找到 `./src/ui/main.rs`，会跳过
`./src-old/ui/main.rs`、同名文件和网址中的主机名或查询参数。支持 Windows 路径和
带空格的目录，例如 `目录：“My Project/src”`。用 `-dir:target` 排除构建目录。
`dir:` 条件不能以斜杠开头，也不能包含空目录段、`*` 或 `?`。

Quick Select 内按 `Ctrl+F` 可回到筛选框并选中当前查询。命令面板和 Quick Select 会根据当前列表的可见高度和实际换行位置处理 `Page Up`、`Page Down`。窗口或字号变化后，下一次布局会重新计算翻页距离。

在 Quick Select 中用 `has:line` 查找带有效行号的位置，`has:column` 进一步要求列号，`has:parent` 只保留有明确父目录的文件路径。可用 `tree:src has:line -has:column` 提取源码树中只有行号的记录，也可写成 `目录树：src 有：行号 -有：列号`。网址的端口不算行号，查询词本身可用双引号包住进行字面匹配。

用 `parent:src` 只看直接位于 `src` 的文件，`tree:src` 则包含其子目录。
用 `tree:src -parent:src` 只看子目录。两种条件都匹配完整父路径，
会区分 `src`、`./src` 和 `/src`，也可写作 `父目录：src` 和 `目录树：src`。

用 `dir:src line:8 col:2` 找到 `src/lib.rs:8:2`。列号也可写作 `column:2` 或
`列号：2、5-8`，只匹配明确标注列号的位置。用 `-col:2` 可排除第 2 列。
无效的目录或列号条件会暂停复制。

代码链接也支持 `#L7-9`、`#L7C2` 和 `#L7C2-L9C4`。例如，`src/lib.rs#L7C2-L9C4`
覆盖第 7 至 9 行，用 `line:8` 可以找到它。需要指定列号时，只匹配链接中写明的端点，
即 `line:7 col:2` 或 `line:9 col:4`。要匹配两个端点中的任意一个，可用 `line:7,9 col:2`。
若要求同时覆盖两行，输入 `line:7 line:9`。再加 `-col:2` 会检查这两行，排除该链接。
复制时保留整个链接。

需要把结果交给脚本时，按 `Shift+Enter` 或点击 **Copy JSON**（窄窗口显示为 **JSON**），
即可按上述勾选规则复制 JSON 字符串数组。即使只有一项，复制内容也会保留方括号，
例如 `["./src/main.rs:7:2"]`。无匹配或筛选条件有误时不会改写剪贴板。

输入 `文件名：main.rs` 或 `name:main.rs` 匹配完整文件名，忽略大小写。
例如，它能找到 `src/Main.RS:7:2`，也会保留复制内容中的行列号。
用 `*` 匹配任意长度的文字，包括空串。用 `后缀：rs -文件名：*.test.*` 排除测试文件，
用 `文件名：“年度 报告*.pdf”` 查找带空格的名称。文件名条件留空、引号不配对、
使用路径分隔符或 `?` 时会暂停复制。要搜索字面量 `name:main.rs`，请输入 `“name:main.rs”`。

相邻的 Markdown 链接会分开列出。例如，屏幕上出现 `[源码](./src/示例 1.rs#L2-L5)` 时，
输入 `type:path 示例`，选中该项后按 `Enter`，即可复制完整的 `./src/示例 1.rs#L2-L5`。
筛选只在本机进行，输入 `?` 也不会请求 AI。复制不会打开链接、回填或执行命令。

打开后列表保持不变。按 `F5` 刷新当前窗格，沿用筛选条件并选中首个匹配项。
使用输入法时，先确认或取消候选文字，再复制或刷新。筛选后按方向键，列表会跟随选中项滚动。
刷新时会清空旧结果，无法读取时可按 `F5` 重试。优先读取终端网格，还可包含最近 32 条已完成命令的
输出。备用屏幕只读取自身网格。每次最多扫描 128 KiB，列出 128 个不同结果，
跳过超过 2,048 字节的单项。出现 **Limited snapshot** 也可能是因为存在截断行或
隐藏文字。将鼠标停在状态提示上可查看哪些内容可能被跳过。
如果无法确认 Shell 顶行是否完整，Quick Select 会跳过这一行。有滚动历史时可向上滚动一行，
让目标内容出现在首行下方，再打开 Quick Select。历史视图中延伸到屏幕下方的长路径也会跳过，
待整条路径可见后再提取。
链接按屏幕上的文字匹配，复制时不会用隐藏的 OSC 8 目标替换标签。
可在 `config.toml` 的 `[keybindings]` 中更改 `quick_select`。

### 命令面板与快捷键设置

命令面板中的应用动作及其当前绑定可在 `Ctrl+Shift+P` 中搜索；这些动作可在
`[keybindings]` 中覆盖，设为 `false` 可解除绑定。Block 视图内的上下文键
`Alt+Shift+F`（过滤）、`Ctrl+Shift+B`（书签）和 `Ctrl+,` / `Ctrl+.`（前后书签）
目前固定，不会被 `[keybindings]` 覆盖。`Ctrl+R` 与 `Ctrl+P` 保留给 shell/readline；
Block 历史统一使用 `Ctrl+Shift+H`。

AI provider、model、endpoint 和 API key 均可在 Settings 的 **AI & Agent** 分组配置；面板输入的 key 会原子保存到独立的 owner-only 文件，绝不会写入 `config.toml`，环境变量仍具有最高优先级。AI 面板的分隔条宽度会随配置持久化。**New chat** 会创建并选中一个新会话，旧会话继续保留在可搜索的 **Chats** 会话库中；会话自动取标题，也可 Rename、Archive/Unarchive，Delete 前会要求确认；会话库上限为 50，槽位全满且当前会话是最后一个未归档会话时，Archive 会在改动任何状态之前被拒绝并提示先删除一个会话，避免留下一个全部已归档、没有可写会话的库。输入框使用 `Enter` 或 `Ctrl+Enter` 发送，`Shift+Enter` 换行，并保留输入法候选确认语义。请求期间可 **Stop**，失败或停止后可按原 chat/context **Retry**；选中 Block 会显示可清除的 context chip，输出被截断时 chip 会明确提示。空会话也提供只填充、不自动发送的快捷提示。

当前选择、每个 chat 的草稿和实际发送的选中 Block 上下文会跟随各自窗口快照恢复；快速关窗会先强制刷新草稿，发送失败或中途退出的问题也会作为可重试 draft 恢复，Ask selected Block 不会覆盖正在编辑的文字，关窗时其内存重试也会转成可恢复 draft/context。集合最多保存 50 条 chat metadata、每个 chat 最多 100 个 turn，紧凑 JSON 总预算仍为 8 MiB；超出总预算时只裁剪最旧的完整问答对，不会删除在途问题，并在对应会话显示 `truncated`。出站请求另保留最近至多 40 个 turn/256 KiB，单条输入、Block 输出和模型文本分别有 64 KiB、64 KiB、256 KiB 硬上限，可见 AI/Agent activity 各限制为 1 MiB，同时最多运行 4 个 provider 请求。非流式成功响应保持 raw bytes，先通过 jagent 的 1 MiB envelope gate 才解码 JSON；非 2xx 响应最多只有前 2 KiB 可进入诊断 JSON 解析器。窗口状态另为完整 chat metadata 预留 64 KiB，Pane/Tab 数据挤压空间时也不会静默删除整个 Chats 库。旧版单会话 schema v1 会自动迁移。后台回复始终绑定发起请求的 chat，切换不会串话，已经 Delete 的 chat 收到迟到回复时会直接丢弃。默认脱敏覆盖 active、non-active、archived chat 及其 draft/context；`--safe-mode` 与 `--no-restore` 的隔离和恢复语义保持不变。

工作流列表在后台刷新，打开时先显示已有结果；刷新保留当前查询和仍存在的选中工作流，关闭后的结果不会重开旧窗口。参数窗口关闭后释放对关联控件与 pane 的引用；提交时再次校验原 pane，失效时保留参数并拒绝回填。

命令面板先显示当前 pane 的命令，磁盘历史随后在后台合并；慢盘不再阻塞窗口打开，加载失败仍保留当前命令，关闭重开不会接收旧窗口的结果。历史回填、工作流与 AI 建议绑定打开时的 pane；确认时该 pane 已退出或不再活动，会拒绝回填。

命令历史支持相对时间筛选，例如 `within:24h exit:1 cargo` 查找最近 24 小时内失败的 Cargo 命令，`older:7d` 查找七天以前完成的命令。中文可用 `近：24小时` 与 `早于：7天`，多次时间条件取交集。时间基准固定为打开本次面板的时刻，重新打开时更新。缺少结束时间或结束时间晚于打开时刻的记录不会匹配时间条件。历史行会显示相对完成时间。

在历史结果中按 `Alt+D` 复制所选命令记录的完整目录，含空格时仍保留原文。复制后面板保持打开，不回填或执行命令。当前源窗格已变化、标题私密、记录缺少目录或路径无效时，剪贴板保持原样。若 `Alt+D` 已绑定其他动作，则使用原绑定。

按 `Ctrl+Shift+H` 后输入 `status:failed cwd:/project cargo`，即可查找在路径含 `/project` 的目录中运行失败的 Cargo 命令。
也可以在 `Ctrl+Shift+P` 中输入 `@状态：失败 目录：/project cargo`。用 `exit:127` 查找特定退出码，用 `status:interrupted` 找回被停止的命令。
用 `cmd:"cargo test" -cmd:--doc -cwd:/tmp` 匹配含连续文本 `cargo test` 的命令，并排除含 `--doc` 的命令和工作目录含 `/tmp` 的记录。
只查在 `/app` 目录中运行的命令，用 `dir:/app`。要包含子目录并排除缓存目录，用 `tree:/app -tree:/app/cache`。
这两种写法都不会匹配 `/apple`。也可输入 `精确目录：/app` 或 `目录树：/app -目录树：/app/cache`。

每条命令只检查最新记录，当前窗格优先。历史模式最多搜索 2,000 条命令，每页最多显示 100 条。
有多页结果时，点击页脚计数两侧的箭头，或按 `Alt+PgDn`、`Alt+PgUp` 翻页。
单按 `PgDn` 或 `PgUp` 在本页内按可见高度翻页。修改查询会回到第一页。
即使预览被截短，仍检索完整保留命令，按 `Enter` 仅回填原文。[更多筛选示例](docs/USER_GUIDE.md#6-统一命令面板历史与-workflow)

命令面板使用模糊匹配；输入 `>` 只看动作、`@` 只看当前窗格和 JSONL 命令历史、`:` 只看 workflow、`?` 提交自然语言命令请求。历史和 workflow 只写入当前编辑行；`?` 请求会绑定当前 Block pane，在块流中显示可 Stop/Retry/Regenerate 的审阅卡，并携带可见的 selected Block 不可信上下文。它与命令纠正、Shell Agent proposal 共用可编辑、复制、动态风险提示的审阅逻辑，主操作只会 **Insert for review**，不会执行。所有审阅式插入都拒绝 CR、LF、Tab、NUL 和终端控制字符，避免多行条目越过“不提交”边界。`Ctrl+Alt+G` 或顶部栏的 **Agent** 开关会打开绑定当前 Block pane 的 Shell Agent；若打开时已选中 finished Block，它会作为可见、可移除的不可信上下文附加。Agent 显示目标、provider/model、shell、回合进度、activity 与实时 prompt readiness，可单独 Stop/Retry 当前模型请求，并可切换持久化的 typo-like 命令纠正。严格 JSON proposal 可复制、编辑、Reject、**Insert only** 或逐条 **Approve & Run**；Insert only 只回填普通 shell 编辑行并在 Agent 上下文记录“未执行”，危险命令执行仍需第二次确认。完成块的退出码和截断输出随后回灌到下一轮；`done` 后可用 **Follow up** 保留上下文追问，回合耗尽后可用 **New task** 在同一 pane 重置 Agent transcript 与预算。

workflow 是 `~/.config/forge/workflows/` 下的 `.toml` / `.yaml` / `.yml` 「保存的带参命令」，四个 jterm 终端共用同一份格式与同一个加载器（`jterm_core::workflows`），因此同一个文件在 anvil / ember / forge / frost 里含义相同。**没有声明 `default` 的参数不能留空**：留空或只填空白时插入被拒绝并报 `missing values: <名字>`，参数对话框在按 Insert 之前就用 “Still needs a value: …” 列出仍然空着的行——`kill -9 {pid}` 不会再插入 `kill -9 `。每行的 **Reset** 会恢复文件声明的默认值；没有默认值的行则回到真正的“未填写”状态。声明了 `default` 的参数（包括 `default = ""`）仍可渲染成空值：**「空值有没有意义」由文件说了算**，手动清空一个有默认值的字段是有意的空值，Reset 才会恢复默认值；清空一个没有默认值的字段是缺值。模板支持 `{name}` 与 `{{name}}` 两种占位符，占位符名两侧的空格会被忽略（`{{ service }}` 等同于 `{{service}}`），`{{ }}` 是字面花括号转义且零参数 workflow 也走同一条渲染路径，未闭合的 `{{` 原样保留。字段类型必须正确：`default = 3000` 这类忘了加引号的值、tags 里的非字符串元素、缺 `name` 的 `[[args]]` 都会连带整份文件被拒绝，并留下 `workflows: skipping <路径>: <原因>` 日志（超限、符号链接、非 UTF-8 同理）。用户目录优先于 `FORGE_WORKFLOW_DIR`、已安装示例和源码树示例，同名先到先得；用户配置目录解析不到绝对路径时该层直接跳过，绝不相对当前工作目录解析。

命令纠正（`command_correction_enabled`，默认开启）只在 Block 命令以 typo 形状的错误失败后触发，且**只在 shell 自己上报了退出状态时**触发——边界推断、日志恢复或来源未知的完成记录不再弹卡，那些卡片建立在归属错误的旧 scrollback 上。它先尝试不出网的本地证据（APT 索引、可执行文件 `PATH`、目标命令自己打印的建议），只有本地证据无法给出候选时才回落到 AI。**这一步回落受 `ai_share_command_context` 管辖，而该开关默认关闭：默认配置下命令纠正不会联系 AI provider，失败的命令、工作目录与至多 8 KiB 终端输出不会离开本机。** 需要 AI 纠错请显式设置 `ai_share_command_context = true`（或 `FORGE_AI_SHARE_COMMAND_CONTEXT=1`）；本地可验证的纠正在两种设置下都照常工作。候选命令统一通过一道安全门：不得引入原命令没有的 shell 控制符、`sudo`/`su`/`doas`、`ssh`/`mosh`/`scp`/`sftp`，也不得新增“管道进解释器”的阶段（原命令已含管道时也一样，`|  sh`、`| /bin/sh`、`| zsh`、`| python3` 都在内），因此扩大权限或范围的纠正——包括 `apt install sud` → `apt install sudo` 这类善意的——会被拒绝；`ls | gerp foo` → `ls | grep foo` 不受影响。卡片显示 `exit {code} · 证据来源` 徽标，失败命令预览截断到 160 字符；纠正永不自动提交，编辑过的候选一律降级为只插入不执行。`--safe-mode` 关闭 AI 与命令纠正。

全新的 Block pane 在没有完成块、也没有恢复到历史块时，会显示一次性使用提示：完成的命令会成为
可复用卡片，点击 header 选择，右键查看更多操作，`Ctrl+Shift+G` 跨块搜索。首次被终端接受的
用户输入、第一张卡片完成或历史恢复后，提示都会永久撤下；清空、过滤或容量淘汰到空也不会在同一
pane 重播。它是不可点击且不参与测量
的浮层，不占用实时提示符的 PTY 行数；alt-screen 接管时暂时隐藏、退出后恢复，因而不会遮住
首次启动的 TUI。Unified 与传统 VTE 模式不显示。

跨块搜索（`Ctrl+Shift+G`）会在长行中显示第一次匹配附近的文字，用省略号标记截断处。
已完成的文本卡片按行匹配正则，跳转和高亮遵循相同的匹配顺序。修改查询时立即清除旧结果。
卡片用下划线标出当前匹配。Unified 会核对整段命令或输出，核对成功后直接显示选中的命中行，
并高亮这一行的首个匹配。长输出超过核对预算、内容变化或原文已丢失时，仍可按保留情况
跳到命令开头或查看快照。
如果卡片的输出筛选隐藏了目标行，或筛选后无法区分重复行，面板会保持打开并提示清除输出筛选。
未开启 **Bookmarked** 筛选时，添加或取消书签后仍可直接在结果中跳转。

跨块搜索现统一提供 `Aa`（区分大小写）、`.*`（正则）和 `W`（整词）三个可组合开关；
`Ctrl+I` / `Ctrl+R` / `Ctrl+W` 可在搜索框保持焦点时切换它们。整词边界按 Unicode
字母、数字和下划线判断，扫描结果与落到对应 VTE 后的高亮使用同一查询配置。`All / Cmd /
Out` 可把搜索限制到全部文本、命令或输出，`Ctrl+O` 循环切换；范围过滤发生在 500 条结果
上限之前，因此另一类文本不会挤占所选范围的结果预算。`Failed` 只保留真正失败的块（不把用户
主动中断算失败），`Slow`
只保留耗时至少 1 秒的块；两者可组合且同样先于结果上限执行。查询为空时直接浏览保留块，无需
先开启筛选；每个符合条件且在所选范围有内容的块生成一条代表结果，筛选可进一步收窄到失败、慢块
或书签。`All` / `Cmd` 的命令行直接来自命令元数据，无需为未使用的大段输出消耗扫描预算。
同一 pane 的连续扫描与刷新会复用已编译查询；无效正则也只编译一次，直到查询或匹配选项变化。
结果列表显示当前位置。`↑/↓` 和 `Shift+F3` / `F3` 循环移动，`Ctrl+Home` / `Ctrl+End`
跳到首条或末条，`PageUp` / `PageDown` 每次移动十条。查询框保持焦点，选中行自动滚入视野。
鼠标悬停不会改选。点结果文字直接定位，点右侧星标只切换该块的书签。
同一块的其他命中行也会同步更新。
查询框有文字时，单按 `Home` 或 `End` 移动输入光标。`Enter` 定位并关闭；`Shift+Enter` 在成功定位实时终端结果后保持面板并
前进到下一条。仅剩快照的结果仍打开快照，不会伪装成可连续定位；失效结果保持原位并显示诊断。
输入查询后，**Copy match** 复制选中的完整命中行，包含预览省略的文字。`Ctrl+Shift+C`
仍绑定到复制时，优先复制查询框里选中的文字，否则复制当前命中行。`Ctrl+C` 保持原有的文本复制行为。
按 **Copy matches** 或未改绑的 `Alt+M` 可按显示顺序复制全部命中行，重复行原样保留，
同一行里多次命中只复制一次。最多复制列表中的 500 行，含换行符在内合计不超过 64 KiB。
内容未经脱敏。浏览模式、搜索或刷新尚未完成、命中行可能残缺、包含不安全的控制字符或超长时，
保留原剪贴板内容。

点 **Context** 或按未改绑的 `Alt+K`，可查看命中行及其前后各两行。它只显示同一条命令或
同一段输出中保留的完整行，用粗体标出命中行。窗口打开后内容固定，`Esc` 返回原搜索。
点 **Copy context** 或按未改绑的 `Alt+C` 可复制显示的原文，含空行，不带行号。
上下文不脱敏，合计最多 64 KiB。邻行过长或含不安全的控制字符时，可单独尝试 **Copy match**。

关闭后再打开会在当前窗口进程内恢复上次有效查询、匹配选项、范围及 Failed/Slow/Bookmarked/
Background 筛选，绝不写入
配置或会话快照；`Ctrl+U` 只清空查询，**Reset** 或 `Ctrl+Shift+U` 会把查询、三个匹配开关、
范围及四个元数据筛选一次恢复默认，
超过 8 KiB 的无效文本不会被记住。鼠标点击任一匹配控件或范围后，输入焦点会自动回到查询框。
面板打开期间每 500 ms 只探测完成块的数量、首尾稳定 ID 与 bookmark revision；新增块、同长度历史
轮换或书签变化会防抖刷新结果，
仍存在的当前命中保持选中，查询/输出正文不会在探测阶段被复制。
Block Search 3.8 在稳定命中已被 retention 淘汰时保留最接近的原结果排名，不再突然跳回首行；
查询、匹配开关或范围发生变化仍作为新意图从第一项开始。`F5` 可立即强制刷新当前索引并保留
选择连续性，且会同步自动探针版本，避免紧接着重复重建。
Block Search 3.9 在标题栏新增可点击的刷新按钮；按钮与裸 `F5` 共用同步版本探针、取消待执行
防抖及保留选择的重建动作，随后焦点返回查询框。`Ctrl` / `Shift` / `Alt` / `Super` /
`Hyper` / `Meta` 修饰的 F5 不会被面板截获，会继续向下传播。辅助技术可读取完整动作名称和
`F5` 快捷键。每次物理按下 F5 到释放期间最多刷新一次，按住产生的自动重复不会连续重建；
若该次按下带修饰键，保持 F5 时再松开修饰键也不会补触发刷新；窗口失焦会清除 latch，避免 GTK
遗漏 release 后永久抑制刷新。
Block Search 4.0 将标题栏收敛为 **Refresh / Reset**，匹配与范围、元数据筛选分别占用下面两行，
两行共用显式的自动水平 overflow；在窄窗或放大字体/主题下，超出自然宽度的控件可
滚动到达，Tab 顺序保持不变而不会被裁掉。窗口级 Capture 控制器按
hardware keycode 记录当前 `block:search` 物理按键，并把同一状态交给 dialog fallback：首次按下
打开或关闭一次，直到 release 前的 repeat 全部只消费，长按不会让面板闪开即关或关闭后再弹回；
中途松开 chord 修饰键也不会把 repeat 泄漏为查询字符；窗口失活会清理可能丢失 release 的
latch。手动刷新会先显示并以中等优先级播报
`Refreshing blocks…`，让该状态完整绘制一帧，下一帧才执行同步、保留选择的有界重建；期间产生的
新查询、筛选意图或再次刷新会取消旧 frame callback，查询焦点仍立即恢复。
Block Search 4.1 在同一元数据行加入 **Background**。Block 后端按 commandless block 分类，
Unified 后端按记录的显式 background 标志分类；搜索结果会把这类记录的命令、退出码与耗时统一
视为空值，因此它不会同时命中 Failed、精确退出码、Slow 或耗时上下限，即使旧数据含有矛盾字段。
空查询时 `Cmd` 不为 Background 合成命令结果，`All` / `Out` 也只使用真实保留输出的首个非空行；
没有快照或只有空白输出就不显示。范围与筛选仍先于 500 条上限执行。Background 会随窗口内搜索
记忆恢复，并由 Reset 一并清除。关闭请求会持续占用当前 dialog slot 直到其自身 `closed` 回调，
所以快速关闭、松键再打开不会创建被旧回调误清的第二实例。
Block Search 4.2 加入 **Bookmarked** 元数据筛选，并与 Failed、Slow、Background 按 AND
组合且先于范围和 500 条上限执行；空查询可直接浏览当前 pane 的书签。书签只在当前运行期保留，
Block 与 Unified 共用 pane-local 集合和单调 revision，已打开的面板会自动感知变化；Unified 仅在
真实记录被 retention 淘汰时清除对应书签，不因输出快照或 chrome marker 丢失而误删。每条结果
都有星标按钮，读屏器会提示添加或取消书签。`Ctrl+Shift+B` 作用于键盘选中的结果。
长按同一物理按键只切换一次，
中途松开修饰键不会重复切换或向查询框泄漏字符。Block 路径仍复用卡片的集中 toggle，因此卡片
星标、CSS、已启用的 Bookmarked 卡片筛选和搜索面板会同步；Unified 结果也可直接创建书签。
Reset 会清除 Bookmarked 搜索筛选，但不会清空书签集合；书签不写入配置、历史或会话快照。

若希望 Block 准确记录命令边界、退出码和 cwd，可加载内置 shell 集成：

```bash
source <(forge --shell-integration bash)
```

也可从已安装的 `share/forge/shell-integration/` 加载 bash、zsh、fish 或 PowerShell 脚本。
若支持的交互式 shell 在启动宽限后仍未发送 OSC 133，Block 会在提示符旁显示原位说明和针对
该 shell 的一行加载命令，可直接复制；随后手动加载集成并出现首个 marker 时，说明会自动撤下。
手动关闭后只保留轻量的 late-marker 监听，不会继续持有整棵 GTK 卡片。
只有通过生命周期与 PTY 前台门禁的 marker 才能撤下说明；伪 marker 不会把状态误报为健康。
`jsh`（自带 marker）、`-c`/PowerShell 单命令或脚本、禁用/替换默认 rc 的 shell、ssh/docker
会话与其他 wrapper 不会显示无法修复当前会话的本地 rc 建议。

Block 模式与 anvil 保持相同的选择语义：`Ctrl+Up` 从最新块进入选择，`Shift+Up/Down`
扩展范围，普通 `Up/Down` 移动 active edge，`Enter` 按终端顺序把所有选中命令回填为
可编辑文本而不执行，`Escape` 取消选择。回填也必须证明提示符 anchor 已稳定、光标仍在 anchor、
可见 suffix 为空且没有正在验证的 Agent/外部提交；键盘、卡片按钮、右键菜单和 reinput API 共用
这套边界，拒绝时不会发送 `Ctrl+U` 或历史文本。`Ctrl+Enter` 直接重跑**单个**选中块的命令
（右键菜单的 **Re-run Command** 等价）：仅限本 pane 里用户自己已经执行过的单行命令，
并且必须同时证明提示符锚点已稳定、光标仍在锚点、可见后缀为空、没有用户/Agent/外部提交，
且 PTY 前台所有权已回到 shell；右键项的启用状态与键盘执行共用这套门禁。
通过门禁后也不会立即提交：Forge 先插入命令，等待共享终端稳定显示字节一致的完整文本，再单独发送
CR，从而覆盖“同步检查为空、异步回显却已有输入”的竞态。
多选、后台块和会被截断为首行的多行命令一律拒绝执行，仍可按普通 `Enter` 回填审阅。
多选回填需要 shell 的 bracketed-paste 支持；否则整次拒绝并响铃，不会静默丢掉首行之后的命令。
卡片提示不再静态声称提示符已就绪：它会显示当前选中数量，单选使用 `↵ recall`，多选明确使用
`↵ recall all`；只有可安全重跑的单选才显示 `Ctrl+↵ run`，其他选区不会宣传不存在的动作。
为降低误删，紧凑提示不宣传 `Delete`，但删除能力与单级撤销保持不变。
选区中的拒绝会消费普通 `Enter` 或 `Ctrl+Enter`，短暂显示 busy、dirty、多选或命令不安全等可见
原因并响铃，然后恢复动作提示；连续拒绝会刷新提示时长，旧状态不会提前覆盖新状态；同一个 Enter
不会继续交给实时终端。淡出的卡片快捷操作区也不参与 pointer hit-test，因此触摸 header 不会命中
看不见的按钮。
含控制符、嵌入 paste marker 或任何经 sanitizer 改写的历史命令也保持只回填审阅。
AI / Agent / 命令面板的建议仍然只 **Insert for review**，永不自行提交。
`Delete` 删除**整个选区**。在命令面板选择 **Undo removing blocks** 可按原来的顺序恢复卡片。
即使删除期间载入了更早的历史记录或执行了新命令，恢复的卡片也会回到原来的相邻卡片之间。
历史容量有限时，优先保留较新的卡片，提示只统计实际恢复的数量。
若一张也放不下，可以调整历史上限后重试。部分恢复后，本次撤销机会即已用完。
每次删除或清空都会替换上一次可撤销的操作。
清空提示里的 **Undo** 只恢复这次清空的卡片，并合并仍保留的书签和多选状态。
如果随后又删除或清空了卡片，旧提示会失效。可用命令面板撤销最近一次移除。
重复清空空窗格不会覆盖撤销记录。全屏程序占用窗格或历史容量不足以恢复任何卡片时，仍可通过 **Undo** 重试。

在 Block 和 Chat 窗格中，可从命令面板选择 **Show only failed blocks**、**Show only slow blocks**
或 **Show only bookmarked blocks**。不匹配的卡片会隐藏，不再占用滚动空间，方向键也会跳过它们。
按 `Ctrl+Shift+F` 查找已完成的命令和输出时，隐藏的卡片不计入结果。符合筛选条件的卡片即使折叠
或滚出屏幕也能搜到。按 `Ctrl+Shift+N`（**Show all blocks**）可清除筛选，未筛选时会跳到最早的卡片。
查找栏打开时，切换或清除卡片筛选会移除旧高亮。下次查找上一处或下一处时，Forge 会用原搜索词
在新的范围内重新查找并更新计数，无需重新输入。
新完成的命令和后台载入的历史记录也会按当前条件筛选。若此时全屏程序仍在运行，退出全屏后才显示匹配的卡片。

**Collapse all blocks** / **Expand all blocks** / **Collapse or expand block** 同样在命令面板里，
用于快速收拢一长串输出；这三个和 Undo 一样默认不占快捷键，可在 `[keybindings]` 里自行绑定
（`collapse_all_blocks`、`expand_all_blocks`、`toggle_block_collapsed`、`undo_clear_blocks`）。
**Collapse selected output** / **Expand selected output** 则明确处理完整的已选完成块集合，
混合选区可直接统一收拢或展开；对应 `collapse_selected_blocks` / `expand_selected_blocks`，默认
不占快捷键。空选区不会退回最新块，任何已选 id 过期都会拒绝整批，无可折叠输出的块保持原状，
提示只统计实际改变的块数。选区、焦点、实时输入与运行中命令状态保持不变，虚拟化高度按批次更新。
折叠状态目前不跨重启保存。空查询浏览、四端一致的相邻 pane 定位与验证命令见
[Block workspace navigation and triage](docs/block-workspace.md)。
卡片 header 的 **Block actions**（⋮）始终可见，鼠标、触摸和 Tab 键都能找到完整操作，
与右键菜单共用同一动作和安全门禁；不必先知道右键或快捷键。菜单高度有界，长菜单可滚动，
反复点击不会叠出多个实例。header 快捷区只保留复制输出与 **Insert for review**，后者只回填
可编辑命令而不执行；过滤、顶部/底部跳转、展开、折叠等统一从菜单可达，窄分屏不再为六个
隐藏图标预留宽度。快捷按钮持有键盘焦点时，鼠标移出不会让它消失；cwd/git/时间/耗时汇成一条可收缩的上下文
摘要，省略后的完整可见文本可通过 tooltip 查看，状态与动作保持独立。

右键多选区域可批量复制命令、输出或完整块；长 Block 提供顶部/底部跳转与 sticky header，
后台异步输出使用独立 Block 样式。历史恢复和撤销清空重建的块与新块拥有完全相同的右键菜单。

命令运行超过 2 秒后，顶部会出现常驻的运行状态条（`▶ 命令 用时` 加一键 Stop），
不必先滚动离开底部才能看到；滚动到历史中时它会立即出现，并在 alt-screen 程序下让位。
被信号停止的命令（`130` SIGINT、`141` SIGPIPE、`143` SIGTERM）使用独立的 `⊘ interrupted`
中性样式。滚动条失败标记、`Ctrl+Shift+X` 失败卡片筛选和跨块搜索的 **Failed** 筛选都会跳过它们，
原始退出码仍完整保留在徽章、导出和历史中。
生命周期由历史恢复、缺失结束 marker 推断或仍不完整时，卡片头部会显示
`recovered` / `inferred` / `incomplete` chip；健康记录与普通后台输出不显示额外状态。

在 Block 或 Chat 的提示符上按 `Alt+Shift+F` 可过滤选中块的输出。未选中时会打开最新块的过滤框。
按 `Escape` 或再次按 `Alt+Shift+F` 可关闭过滤框并返回提示符。下次打开时仍保留原查询。alt-screen 程序运行期间，`Ctrl+Up` 不会进入块选择，
`Delete` 也不会删除隐藏的块；进入 alt-screen 会清除既有块选择。

在块内拖选文本（用于复制）之后，键盘焦点会落在那张卡片上。此时所有 Block 快捷键
依然可用：方向键、`PageUp/PageDown`、`Home/End`、`Ctrl+Up` 进入选择、书签跳转、
`Alt+Shift+F` 过滤都照常工作；有选中块时 `Enter`/`Ctrl+Enter`/`Delete`/`Escape`
按卡片提示条的字面意思执行，没有选中块时它们仍然把焦点交还实时提示符。
若焦点位于卡片 header 按钮，普通 Return/Space 仍按 GTK 约定激活该按钮；`Ctrl+Enter` 才是
明确交给 Block 的重跑手势。
普通打字始终把焦点带回提示符。

后台输出只会在提示符空闲且用户尚未开始编辑时归入独立 Block；一旦输入开始，后续输出保持在当前终端中，避免把 shell 回显、补全或交互输出错误拆块。

## 许可证

forge 以 **MIT OR Apache-2.0** 双许可证发布，使用者可任选其一；完整文本见
[`LICENSE-MIT`](LICENSE-MIT) 与 [`LICENSE-APACHE`](LICENSE-APACHE)。向本仓库提交
贡献即表示贡献者同意按相同的双许可证条款授权该贡献。仓库许可与 crates.io 发布
是两个独立决定，因此 Cargo 包目前仍保留 `publish = false`。

## 安全默认值

- 原始与出站脱敏后的 system prompt 都受 64 KiB 硬上限约束；可选分隔符与完整的 history 省略计数 notice 必须同时容纳，否则请求 fail closed，不会截断高信任指令。预先有界的 history 若仍被 jagent 报告省略，请求同样拒绝发送。
- AI 会话的公开 owning-string `Turn` 只支持序列化；恢复必须通过有预算的 `ConversationSnapshot::from_json` decoder，不提供可绕过该边界的普通 serde 反序列化。
- 新安装不会写入任何远程主机、用户名、IP 或个人路径。
- OSC 52 远程剪贴板写入默认关闭。
- AI 会话库默认对常见云密钥、PAT、JWT 和私钥进行脱敏，覆盖 active、non-active、archived chat 以及草稿和 Block 上下文。
- Agent 只支持显式选中的 Block pane；prompt 忙或已有输入时拒绝提交，危险模式会醒目标注，但最终批准仍由用户负责。
- 命令纠正默认不出网：AI 回落需要显式打开 `ai_share_command_context`，本地证据（APT 索引、`PATH`、目标输出）始终留在本机。发往 provider 的字段全部以 `_untrusted` 键单独标注并在写入前净化，provider 应答有大小上限，超限直接拒绝而不解析。
- workflow 只从解析得到绝对路径的搜索层加载（`HOME` 未设置时不再退化成 `./.config/forge/workflows`），符号链接文件由 `O_NOFOLLOW` 拒绝，命令模板与 name/description/tags 一样要通过不可见 / 双向字符检查；任何一项不合格就拒绝整份文件，而不是抹掉坏值后照常加载。
- 命令纠正的自动 helper 探测只执行 root 或当前用户拥有、且 group/other 不可写的规范化可执行文件，整条路径的每一级目录同样校验。属于第三方用户、排在 `PATH` 前面的同名程序不会被拉起（这也意味着这类机器上没有可用的本地证据，纠正会直接不出现）；forge 以 root 运行时系统 helper 仍然可用。
- Agent snapshot 只通过 jagent 的有预算 decoder 进入内存，Forge 再直接审计该 bounded view 的 proposal 连续性、观察生命周期和状态绑定，不会二次走普通 serde collection 解码。
- 可执行 Notebook 在独立进程组运行，关闭或停止 cell 会终止其进程组；安全模式完全禁用 Notebook 执行。
- 命令历史只保存 command、cwd、exit code 和完成时间，不保存输出，并限制单条/总文件大小。
- Block 历史加载失败后，Retry 会重新加载；重试仍失败时常驻提示会再次显示，不会因先前错误已读而静默消失。
- Unified 历史解码会校验所有条目，但只保留最新 64 条记录，避免大量微小条目撑大临时数组；不完整恢复仍保留原文件。
- Unified 历史恢复失败后会保留原文件，空 pane 关闭和后续保存都不会覆盖它；pane 内常驻提示会说明修复或移走文件后需重新打开。更换历史路径也必须先恢复该路径，不能继承旧路径的写入许可。
- 恢复上限舍弃标签或拆分布局时，原始窗口快照会先保留为恢复副本；若无法保留，窗口会报告并暂停会话保存。恢复副本沿用最多 8 份的既有保留策略。
- 窗口快照目录读取出错或超过 4,096 项时，Forge 跳过本次清理，`forge --doctor` 将快照数量标为 `unknown`。
- 每个窗口使用独立的原子会话快照；并发窗口互不覆盖，崩溃遗留快照会在下次启动回收。恢复时跳过无效或超限布局不会把活动选择移到其他标签；选中布局无法恢复时，选择其前方最近的保留标签，没有则选择第一个。
- 配置、会话快照、JSONL 命令历史和 Block 历史使用 owner-only 权限；关键替换路径使用同步写入与原子 rename，降低信息泄露和断电损坏风险。
- `forge-support-bundle` 不读取或打包上述内容，只报告脱敏诊断与文件元数据，并以 `0600` 创建归档。
- 项目采用 `MIT OR Apache-2.0` 双许可证；Cargo 包仍有意保留 `publish = false`，不将仓库许可自动等同于 crates.io 发布。依赖继续由每周 RustSec 审计与 Dependabot 检查。

进一步说明见 [用户指南](docs/USER_GUIDE.md)、[架构说明](docs/ARCHITECTURE.md)、[Block 模式验收清单](docs/BLOCK_MODE_ACCEPTANCE.md)、[AI / Agent / Chat 验收矩阵](docs/AI_AGENT_CHAT_ACCEPTANCE.md)、[性能指南](docs/PERFORMANCE.md)、[发布流程](docs/RELEASING.md) 和 [Tailscale/SSH 配置](docs/tailscale-setup.md)。参与开发前请阅读 [贡献指南](CONTRIBUTING.md)、[安全策略](SECURITY.md) 与 [变更日志](CHANGELOG.md)。

### Files 远端文件安全约束

远端重命名/移动、复制和目录上传的发布阶段需要 Linux、Python 3，以及 libc 和目标文件系统支持 `renameat2(RENAME_NOREPLACE)`。探针先在目标文件系统检查该能力；不支持时明确失败，不回退到普通 `mv`，也不安装远端软件。浏览、新建空文件和单文件硬链接上传不依赖 Python。

上传目录先在本地生成有界、私有的完整归档，确认 tar 成功后才连接远端发布；远端在私有同父目录 staging 内解包并原子拒绝同名目标。失败不会删除其他进程创建的目标。子进程组在主进程被回收前终止；非阻塞管道和期限确保继承管道的逃逸子进程无法让取消或超时永久等待。

### Native Chat terminal mode

Select `forge --mode chat` or `terminal_mode = "chat"` for right-aligned command
capsules, wide output cards and a docked native multiline shell composer. This
is independent of AI Chat and needs no LLM. The original PTY, shell editor,
completion, password input and interactive applications remain in control;
running commands and alternate-screen programs temporarily own the same native
terminal. Existing defaults and existing panes are unchanged. See
[Chat mode behavior and acceptance](docs/CHAT_MODE_ACCEPTANCE.md).

### Source install upgrades

`./scripts/install.sh` installs the executable to `~/.local/bin` by default.
`--prefix PATH` selects `PATH/bin`; `--bin-dir PATH` overrides only the binary
directory. Existing binaries are replaced atomically.

The configuration is installed to `${XDG_CONFIG_HOME:-$HOME/.config}/forge/config.toml`.
A missing config is created from the bundled defaults. An existing config
without an installation record is adopted unchanged. The installer records its
template beside the config in `.config.toml.installed-defaults`; subsequent
installs compare the old and new **template fields**, including nested tables.
Changes only to values, comments, ordering, or array lengths keep the config
byte-for-byte and create no backup. Optional sections, custom colors, and fields
materialized by the running application do not count as a template update.
Added, removed, or renamed template fields trigger a private
`config.toml.backup.<unique suffix>` copy and atomic replacement with the new
defaults, unless the current config already has the new fields. The template
record advances only after a successful update. Copy selected custom settings
back from the backup after a field change, or use `--no-config` to skip both
config and template-record updates.

Comparison uses Python 3.11+ `tomllib`, or `tomli` on older Python 3 versions.
If the parser is unavailable or either file cannot be parsed, the installer
reports the reason and keeps the existing config. Symlinked configs are left
unchanged. `--dry-run` does not write binaries, configs, or backups.

An already-running terminal keeps its current process; restart it to use the new
binary and configuration. If an older copy comes first in PATH, the installer
prints the conflicting path.

When installing to the default path, an older `~/.cargo/bin/forge` is backed up
inside a private `.forge.backup.*` directory and replaced with a compatibility
symlink to `~/.local/bin/forge`. This prevents the old PATH entry from launching
stale code. Repeated installs reuse that link. Uninstall removes only a matching
compatibility link and leaves the backup available for recovery. Other prefixes
and unrelated PATH entries are not modified.


### Agent management

Open **Agent Sessions** using the grid button in the top bar,
**Ctrl+Alt+Shift+G**, or the command palette. The `open_agent_sessions`
keybinding (also accepted as `agent:sessions`) can be rebound in configuration.
This manager discovers existing Codex and Claude CLI history across projects,
including custom `CODEX_HOME` and `CLAUDE_CONFIG_DIR` locations. It is separate
from the isolated-worktree Tasks dashboard and does not require an API key.

The **Agent Manager** adds quick views for active conversations, recorded input
requests, observed live CLIs, pins and local archives. Choose a project and its
subdirectories, give conversations local names and tags, or archive and restore
them without changing provider history. **Save** and **Revert** act on the selected
conversation; unsaved drafts survive row changes and background refreshes.
Saved organization is shared with Anvil, Ember and Frost on the same account.

Search by project, title, session ID, branch, or conversation preview; combine
provider and recorded-state filters. Aliases and tags are searchable too:
`provider:codex tag:review`, `title:"release plan"`, `project:/work/repo` and
`-tag:done` can be combined. Invalid queries explain what needs correcting.
Select a conversation to inspect its
original directory, branch, recent text and exact resume command, then choose
**Resume in New Tab**. The provider receives an argv directly in a conventional
PTY at the original project directory. Selecting a session already opened by
this window focuses its existing terminal. Missing directories and archived
sessions show an explanation instead of launching in the wrong project.

Discovery runs on a bounded background worker and refreshes while the manager
is open. Transcript states are labeled as *last recorded*; they do not claim a
process is still alive. No provider is started until explicit confirmation.

The **Tasks** panel adds Attention, Recent, Oldest, Title and Project sorting,
plus **Next needs you** navigation across the visible tasks. Filters and sorting
preserve task identity and follow-up drafts. See the
[Agent management guide](docs/agent-management.md) for the workflow, search syntax
and storage compatibility details.

**New task** now creates work directly from a project, with a multiline goal,
provider choice and an optional explicit validation recipe. Worktree preparation
keeps the form and draft available until registration succeeds. **Details**
shows the real repository, runtime and validation state; authored work without
a validation recipe uses the explicit **Accept reviewed work** action. Native
Codex, Claude and Kimi start through the existing consent and approval gates.

In Agent Manager, independent checkboxes support atomic batches of up to 256
sessions: pin/unpin, archive/restore and add/remove one tag. The selected,
visible and hidden counts make filtered selections explicit. Failed writes
retain the selection and drafts, and organization never starts a provider.

Resuming a conversation that another CLI is still running asks for **Resume
anyway** before a second process is started. Background refreshes never move
your selection, and **Copy command** copies the exact resume command. In the
Tasks panel, **Hide** keeps the worktree and **Hidden tasks (N)** restores a task
to its previous state; the top-bar Tasks button shows how many tasks need you.

Cargo, Nix and Flatpak use the exact `jterm_core` Git revision recorded in
`Cargo.lock`. After repinning, run `python3 scripts/check-shared-core-pin.py`
to check the production source metadata.

Resume resolves the CLI executable and its runtime when activated, including
Node installations managed by NVM when a desktop launcher supplies a minimal
`PATH`. The resolved runtime search path applies only to the new CLI process.


### Codex IDE 的对话导航、查找与草稿

点击左侧活动栏搜索下方的 **Codex IDE** 对话图标，选择并确认本机项目目录。折叠标签侧栏后，该入口仍可使用。
也可按 `Ctrl+Shift+P`，输入 `codex ide`，选择 **Show Codex IDE**。可自定义快捷键 `open_codex_ide`。搜索 `codex cli` 则定位到 CLI 会话列表。
项目标题栏的 **提问目录** 显示已加载、已确认的提问总数。打开目录，按编号和摘要直接跳到某一问，
也可以用 **上一问** 和 **下一问** 逐条定位。上滚阅读或定位到提问后，
流式回复不会把你拉回底部。出现 **有新消息 ↓** 时点击该按钮，或随时用 **回到最新** 恢复跟随。
加载更早记录会保留当前阅读位置。查找期间，从目录选择提问会退出查找。

打开 **会话文件** 可按路径筛选已加载消息中的项目文件引用，最近提到的文件排在前面。
同一文件在每条消息中只计一次，最多收录最近 256 个文件，每次显示前 48 条匹配。
多次提及时，编号从最早的 1 开始，默认选中最新消息。用 **上一处**、**下一处** 选择，再点 **定位** 跳到原消息。
筛选和流式更新会保留手动选择，原消息移出记录后回到最新一处。
**插入** 把相对路径追加到草稿，**预览** 在确认后读取本地文件，只使用所选消息提供的行列位置。
索引只使用已有引用，不扫描磁盘。**变更记录** 表示 Codex 在文件变更操作中提到了该路径，不能据此认定磁盘内容已经改变。

**补充本轮**　当 Codex 仍在工作时，在消息框里输入补充说明，点击 **补充本轮**，即可把文字交给当前回合。
只支持不带附图的纯文字，最多 64 KiB。等待审批或上次补充确认时不能继续提交。按 `Ctrl+Enter` 不会补充本轮。
送达确认前可继续编辑。服务端确认后仅清除同一会话中保持原样的草稿。新编辑内容、附图、被拒绝或未确认的草稿会保留，重发前请核对会话记录。

**按提问回看变更**　在 **会话文件** 里选择 **按提问**，可以追溯同一文件在哪几轮出现过变更。
列表按最近提问在前显示原编号、摘要和文件数。输入关键词可查提问全文和相对路径，忽略大小写。
匹配提问时显示该问的全部收录文件，仅匹配路径时只列出命中的文件。每页最多 48 个位置，可翻页。
点 **看提问** 跳到原文，点 **看变更** 展开该问中该文件的最后一条变更记录。点 **返回变更** 或按 `Esc` 可回到原筛选和页码。

列表只使用已加载、已确认的提问和已收录路径对应的文件变更记录。没有对应提问的早期记录会略过，可尝试加载更早的对话。
浏览不会读取磁盘或修改已选位置、草稿和已阅进度。要标阅或批注最新变更，请切回 **变更记录**。

输入 `#3` 可只看第 3 问。输入 `#3 src/` 则只匹配该问的文件路径，即使提问正文含有 `src/`。编号跟随当前提问目录，加载更早记录后可能变化。用 `##3` 搜索字面内容 `#3`。
筛选只命中部分路径时，点 **审查匹配** 可将该问跨页匹配的文件加入只读审查草稿，排除筛选隐藏的文件。

点 **整组审查**，可将该问的全部收录路径一次追加到只读审查草稿，包括其他页和筛选隐藏的路径。按钮数字表示文件总数。
草稿保留原文，追加提问编号、审查要求和路径，不带入提问正文或差异，不自动发送。相同请求已在草稿中或追加后超限时不重复写入。

**跟踪审查进度**　在 **会话文件** 中选 **待审查**，可跨提问查看尚未标为已阅的变更文件。
点 **看变更** 直接展开该文件最近一次变更记录，保留你手动选择的引用位置。
读完点 **未阅** 标为 **已阅**，可在 **变更记录** 中再次点击撤销。进度按全部已收录的变更文件计数，不受路径筛选限制。

已阅标记只保存在当前会话窗口，不会批准操作或改动文件。关闭菜单后标记仍保留。
同一文件有新变更、对应记录的内容或状态更新、记录移出索引时，该文件需重新核对。

**连续审查**　点击进度旁的 **下一未阅**，按会话文件列表顺序循环展开每个未阅文件的最新变更。
范围覆盖全部已索引文件，包括当前筛选和显示范围之外的文件。一次变更涉及多个文件时，审查栏逐一显示对应的相对路径。
在审查栏点 **标为已阅** 或 **撤销已阅** 可手动更新进度，点 **下一未阅** 继续，点 **退出** 收起审查栏。
跳转会保留筛选、勾选和引用位置，不会自动标为已阅、读取本地文件或批准操作。当前记录更新或移出后，审查栏会收起。

还有其他未阅文件时，点 **已阅并下一项** 可标记当前文件并直接展开下一份未阅变更。
最后一个文件点 **标为已阅** 即可完成，审查栏会停留在此处，方便撤销。

点审查栏的 **批注** 可直接编辑当前文件的批注，即使该文件不在筛选结果里。保存或取消后回到审查栏，草稿和已阅进度保持不变。
若编辑期间变更内容已更新，请核对新版本后点 **确认并保存**。输入法组字时，按 `Esc` 只取消组字。
编辑批注时按 `Esc`，松开后收起面板，未保存的内容会保留在当前会话。

**逐文件批注**　在变更记录下点 **批注**，输入多行文字并保存。每个会话最多给 32 个文件各写 2,000 个字符。
切换到 **已批注** 可按批注正文或相对路径筛选，批注、按提问和常规路径列表分别保留筛选条件。点文件下方的 **已批注** 可修改或删除。
点击 **批注追问**，按首次保存顺序把全部有效批注和对应路径追加到草稿。
这一步保留原草稿、批注和已选行列，不读取文件、不发送消息，也不会批准操作。超过草稿上限时不会插入部分内容。

文件变更更新后，旧批注会显示 **待核对**，重新确认并保存后才能加入追问。变更移出索引后仍可以在 **已批注** 中复制或删除旧批注。
**切换对话继续审查**　同一项目窗口会在内存中保留当前对话和最近离开的 8 个有审查记录的对话。历史列表以 **【审查】** 标出可找回记录的对话。
返回时，只有首批历史中已完成且完整匹配的变更才会恢复已阅和有效批注。记录缺失、差异截断或版本变化时，旧批注会进入 **待核对**，已阅会取消。
稍后加载更早的历史不会自动确认旧批注。请核对后重新保存批注并手动标阅。
切换前请先保存正在编辑的批注，未保存的编辑和文件选择不会随对话恢复。归档当前对话、超出保留数量或关闭窗口会移除相应记录。重要内容请提前复制清单或原文。

**复制清单**　点击已阅进度旁的按钮，把全部已索引变更文件的 Markdown 审查清单复制到系统剪贴板，包含筛选外的文件。
清单按文件列表顺序列出相对路径、已阅勾选框和有效批注，待核对批注只统计跳过数量。清单不附带差异、执行记录或会话消息。
复制不会改动已阅状态、选择或草稿。对外分享前请检查自己写下的批注。

**跨文件审查**　在 **会话文件** 中选 **本轮变更**，勾选实现文件，再切回 **全部** 补选测试文件。
**本轮变更** 只列出最近一次已确认提问后有变更记录的文件，待发送的提问不计。**变更记录** 覆盖整个已加载的会话。两种筛选都保留文件的所有提及位置。
每个文件可选一处。勾选会锁定当前消息和行列，取消勾选后可另选位置。
**选本页** 按显示顺序补选，合计最多 32 个。切到 **已选位置** 可按选择顺序核对整份清单，此时路径筛选暂停生效。

**插入所选** 把全部已选位置追加到现有草稿，包含被筛选隐藏的文件。**审查草稿** 还会请 Codex 按严重程度检查正确性、回归风险和测试缺口。
两者都保留附件，不读取文件、不发送消息。审查指令不会改变执行权限，需要限制写入时请在发送前选 **只读**。
追加成功、点击 **清空** 或切换会话会清空选择。关闭菜单会保留选择。原消息消失或引用位置变化时，对应选择自动移除。

点提问旁的 **复用** 可把原文追加到草稿，点回复旁的 **引用** 可插入当前回复的 Markdown 引用。
代码块旁的 **引用代码** 只插入这一段，自动添加 Markdown 围栏并留出空行供你继续输入。
这些操作保留草稿和已有附图，不带入历史附图，不执行代码或自动发送。追加后若超过 128 KiB，草稿保持原样。

在消息框按 `Ctrl+V`，可把剪贴板里的 PNG、JPEG、WebP 或 GIF 附到当前草稿。普通文本仍按原样粘贴。
点击附件上的 **×** 可移除。每条消息最多 8 张图，粘贴的图片合计不超过 8 MiB。只有发送时才会把图片交给 Codex，无需在项目中保存截图。

模型菜单按本机 Codex 返回的能力列出推理档位。支持时可直接选 `max`、`ultra`、`persistent`。
空闲时可在 **附图** 旁选择 **只读**、**工作区写入**（默认）或 **完全访问**，从下一条消息起生效。
完全访问需要再次确认，允许 Codex 读写项目外文件、联网并执行命令，无需逐次批准。新建或恢复其他对话会退出完全访问。
权限选择不会修改全局配置，也不能覆盖组织或操作系统的限制。

在状态行可选择模型和推理强度。收到进度更新时，点击 **计划** 或 **思考** 展开滚动查看详情。
有审批请求时，可在审批区单独滚动核对完整请求（JSON），包括长命令的末尾。**拒绝** 和 **仅允许本次**
只处理当前请求，下一条需重新核对并单独操作。

点击 **查找消息** 或按 `Ctrl+F`，按文字查找已加载的消息、代码和操作详情。范围默认是 **全部**，
也可以只看 **提问**（已确认）、**回复**（含计划）、**操作** 或 **变更**。匹配不区分大小写。
选 **变更** 可直接在已加载的文件变更记录和差异预览中搜索，跳过普通回复和命令输出。

用 `Enter` / `Shift+Enter` 或 `F3` / `Shift+F3` 逐处定位。同一条回复里的正文、引用和代码都可逐处查看。
例如代码块里有五处 `timeout`，按 `F3` 可依次跳到每一处。重复显示在操作详情开头的标题只计一次。
在查找框按 `Alt+↑` / `Alt+↓` 可跳至上一条或下一条匹配消息的首处，按 `Alt+Home` / `Alt+End` 跳至首末处。
切换范围或加载更早的记录时，仍匹配的消息会保留当前命中序号。

输入 `#3` 可逐条查看第 3 问及其回复和操作。输入 `#3 src/main.rs` 只在这一问中查找路径。
用 `#last` 或 `#last 失败` 跟踪最近一条已确认的提问，还可以配合 **变更** 等范围缩小结果。
编号和已加载的提问目录一致，加载更早记录后可能变化。用 `##3` 或 `##last` 查找字面内容。

点 **定位原文** 或在查找框按 `Alt+Enter`，即可退出查找、暂停跟随并停在命中处。定位到操作时，该操作会保持展开。
清空查询或按 `Esc` 关闭查找会还原阅读位置和临时展开的操作。关闭查找或切换会话后，范围恢复为 **全部**。
查找不会发送草稿、处理审批或中断回合。

**筛选历史**　输入会话标题或 ID 的一部分，或用 `@review` 找带 **【审查】** 的会话，用 `@draft` 找带 **【草稿】** 的会话。
用 `@work` 一次找出带任一标记的会话，用 `@both` 只看同时带两种标记的会话。
可以在一个前缀后加空格和关键词，例如 `@work 支付` 或 `@both abc123`。匹配忽略大小写和首尾空白，只搜索标题和 ID，不搜索批注或草稿正文。
前缀开头多写一个 `@` 可按字面搜索，例如 `@@work` 搜索 `@work`，`@reviewed` 等较长单词直接按原文搜索。
筛选时保留 **新对话** 入口。当前会话不在结果中时，下拉框会显示 **当前对话（列表外）**，仍可继续编辑原草稿。

未发送的文字和图片附件会按会话保存在当前项目窗口的内存中，切回即可继续编辑。
历史列表用 **【草稿】** 标识其他会话中尚未发送或需要找回的内容，新对话也有独立草稿。
发送后可立即编辑下一条，包括在回复和等待审批时引用、复用或附图。要另开一轮，请在本轮结束后手动发送。符合条件的纯文字也可点击 **补充本轮**。
上一条消息在确认送达前会单独保留。未确认送达时，编辑框为空就恢复原稿，已有内容则通过
**切换暂存草稿** 逐份找回。重发前请先核对会话记录，以免重复发送。
如果会话中出现 **发送未确认**，点 **复制原文** 可以取回文字，保留原有空格和换行。复制不含提示或附件，也不会重发。仅有图片时请从草稿中找回附件。
使用输入法时，按住 `Esc` 取消组字不会中断任务。若要中断，请先松开再单独按一次 `Esc`。
归档前需先处理当前会话的草稿。关闭窗口时如有未发送的草稿，会提示确认。草稿不写入磁盘。

### Antigravity CLI 主屏阅读

在本地终端运行 `agy` 开始对话。用 `agy --continue`（或 `agy -c`）继续最近的会话，
用 `agy --resume <ID>` 或 `agy --conversation <ID>` 恢复指定会话。带初始问题启动可用
`agy -i "解释这个项目的测试入口"`。在 Block 或 Chat 的主屏对话中，有历史输出时，
用滚轮或 `PageUp` / `PageDown` 翻阅。
切到备用屏后，翻页由 agy 处理。未登录时，agy 1.6.4 会先显示登录选项。
可以用上下键移动，按两次 `Ctrl+C` 退出。`agy agentview --needs-you` 使用原生会话导航。
`agy -p`、`--print`、`--prompt`、`--hub` 和管理子命令均不启用对话阅读。
用 `JTERM_AGENT_SCROLLBACK=0` 启动终端可关闭主屏阅读适配。

### Codex CLI 侧栏与主屏滚动

Codex 默认按自己的配置选择屏幕模式。

在 Block 和 Chat 中，全屏 Codex 仍决定每格滚轮移动多少行。终端比对滚动前后的文字，确认行高和位移后，只平滑移动对应的正文区域。中英文混排触发行高调整时，会短暂保留上一帧，避免输入栏跟着上下跳。
无法确认连续文字、正在选择文本或系统关闭 GTK 动画时，直接显示原生画面。要单独关闭这项效果，可在终端的 config.toml 顶层设置 `codex_smooth_scroll = false`，然后打开新终端。无需改动 Codex 配置。

在 Codex CLI 0.179.0 的输入框中执行 `/agents` 可打开 Command Center。聚焦文件预览时，按 `Ctrl+X` 再按 `c` 可回到输入框。

本地全屏 Codex 支持 Command Center、对话和文件预览分别滚动。将鼠标移到要阅读的栏上滚动，分隔线和其他栏保持原位。连续滚动和反向滚动会缩短过渡时间，避免画面落后于滚轮。每格滚动的距离仍由 Codex 决定。切换文件、调整窗口或多栏同时变化时，如果无法确认哪个区域在滚动，终端直接显示最新画面。

在本地全屏 Codex CLI 会话中，可以直接操作回复和侧栏里的图片。

- **左键单击** 用系统默认图片查看器打开预览图。
- **`Ctrl` + 左键单击** 复制预览图到剪贴板。已有的链接仍优先按链接处理。
- **`Ctrl+Shift+V` 或 `Shift+Insert`** 粘贴文字或将剪贴板中的截图添加为附件。
- **`Shift+Enter`** 在输入框里换行，继续编辑草稿。

打开或复制的图片保留 Codex 发给终端的像素，分辨率可能低于原文件。
图片粘贴已在 Codex CLI 0.179.0 上验证。使用旧版时可直接按 `Ctrl+V` 让 Codex 读取截图。

通过 SSH 连接后，在远端全屏 Codex CLI 中按 **`Ctrl+V`** 可添加本机截图。看到 `[Image #1]` 后再发送。
终端会复用已有 SSH 连接，或对已信任的主机使用免交互认证，无需转发 X11。
仅上传纯图片剪贴板中的 PNG、JPEG、WebP 或 GIF，单张上限 8 MiB。
图片保存在远端私有目录 `/tmp/jterm-codex-<随机值>/`，供稍后提交时读取，直至用户或系统清理。
此流程已用 Codex CLI 0.180.0 验证。

在支持侧栏的 Codex 全屏会话中，点击回复里的图片链接即可在侧栏预览。
在本地全屏 Codex CLI 0.180.0 中，按 `Ctrl+X` 再按 `t` 打开 **Open in sidebar**。
用方向键选中 **Files** 下的文件，按 `Enter` 只在侧栏预览。单击回复里的文件链接也能预览。
要编辑源码或文本文件，在列表中直接按 `e`，或在预览获得焦点后按 `e`。Vim9 会打开原文件，沿用你的 `~/.vimrc` 和插件。
用 `:wq` 保存退出，或用 `:q` 退出未修改的文件，回到原会话和预览。无法核对原文件路径时不会启动 Vim。
打开预览后，按 `Ctrl+X` 再按 `s` 聚焦侧栏，按 `Ctrl+X` 再按 `z` 可放大或还原预览。
按 `Ctrl+X` 再按 `c` 回到主输入框。
打开多张图片后，用 `←` 和 `→` 切换，按 `Esc` 关闭当前预览。调整窗口大小时，图片会随侧栏重新定位。
此功能适用于 Block、Chat、Unified 和普通终端 pane。

本机前台运行 Codex CLI 时，鼠标移到回复中的 `sandbox:/mnt/data/…` 路径上会显示手形指针。单击路径即可在原生侧栏查看图片、报告、表格或 ZIP 文件，无需按 Ctrl。拖选文字不会打开文件。文件必须仍在本机的 `/mnt/data` 目录内，远程会话和符号链接不支持本地预览。

在本地全屏 Codex 中，单击文件链接即可预览。按 `Ctrl+X` 再按 `s` 聚焦侧栏。当底栏同时显示 `c copy path` 和 `p show path` 时，可以使用下表中的快捷键。
按 `Ctrl+X` 再按 `z` 放大预览。在 Codex CLI 0.179.0 中，即使窗口仅有 20–24 列，只要放大后底部两行分别显示 `esc close` 和 `c copy path …`，快捷键仍可用。窗口更窄时请先加宽。没有路径视图的旧版（如 0.172.0-alpha.2）保留原生按键。

**原生侧栏预览**　在 Codex 的文件栏按 `o`、双击标签文件名或单击底部的 **o open with…**。可以查找文字、缩放图片、翻阅 PDF 或切换工作表和 SQLite 表。按 `Alt+PageUp`、`Alt+PageDown` 翻页，按 `Alt+Home`、`Alt+End` 到首末页，也可按 `Ctrl+J` 选中页码，输入数字后按回车跳转。按 `Ctrl+R` 刷新，原页已不存在时回到首页。KRA、KRZ 和 ORA 优先显示合并图。Sketch、ODG、OTG、FCStd 和 3MF 可查看内嵌缩略图。CBZ 按文件名中的数字顺序翻图，末尾保留文件清单。CSV、TSV、TAB、PSV、XLSX、ODS 和 SQLite 每页最多显示 200 条记录。宽表每 16 列一页，后续列组重复首列方便对照，翻完所有列再看下一批记录。工作簿和数据库按连续页码切换到下一张表。长日志、JSONL 和压缩包目录也可翻页。点击 **Open in default app** 或在原生预览中按 `Ctrl+O`，可用系统默认应用打开原文件。预览失败时也能使用此按钮。按 `Esc` 或点关闭按钮返回。[支持的格式、可选依赖和限制](docs/codex-native-preview.md)

侧栏还可以用翻页键切换 OBJ、STL 和 ASCII PLY 的四个视角，或在 GPX、KML 和 GeoJSON 的离线图形与原文之间切换。NPY、NPZ 可查看数组形状、类型和数值样本，ICS、IFB 与 vCard 文件按日程或联系人翻页。

**HTML 网页预览**　在源码侧栏按 `o` 或双击标签上的文件名，在独立的 WebKitGTK 窗口中渲染本地 `.html`、`.htm` 或 `.xhtml`。单击文件链接只看源码，不运行脚本。按 `Ctrl+R` 或 `F5` 刷新。按 `Esc` 依次收起查找栏和预览窗口，`Ctrl+W` 可直接关闭窗口。原会话和源码仍保留。

**页内查找**　按 `Ctrl+F` 或点击放大镜查找渲染后的文字，默认忽略大小写。按 `F3` 或在查找框中按 `Enter` 跳到下一处，加按 `Shift` 返回上一处，首尾循环。查找栏打开时，按 `Ctrl+I`（**Aa**）区分大小写，按 `Ctrl+B`（**Ab…**）限定词首。两项可组合。查找 `alpha` 时，词首模式会命中 `alphabet`，跳过 `xalpha`。

搜索词最长 1,024 个字符。若粘贴后显示 `Max 1024 chars`，请缩短并核对搜索词。每次跳转或刷新都会重新计数，页面脚本增删文字后也能查看最新结果。刷新时会保留查找词和选项，避免跳回第一处。收起查找栏后，按 `F3` 继续查找。切换文档会清除查找词和选项。

**缩放**　`Ctrl++` 或 `Ctrl+=` 放大，`Ctrl+-` 缩小，`Ctrl+0` 恢复 100%。数字小键盘上的加、减和零也可配合 `Ctrl` 使用。也可在标题栏用加减按钮调整 30% 到 300% 的缩放比例，点击百分比复位。刷新会保留缩放比例。

**Live**　网页预览默认自动更新。保存页面或已加载的本地资源后，连续保存会合并为一次刷新。加载期间的更改会等本次加载结束后再刷新。若当前段落有稳定的 HTML `id`，即使上方增删了内容，预览也会尽量把它留在屏幕原处。找不到该段落时恢复滚动偏移，旧版 WebKit 使用内置的位置恢复功能。

编辑器暂时移走页面时，Live 会保留已显示的内容并提示 **Waiting for page to be saved…**。即使在文件缺失时手动刷新，仍可修改查找词和选项。页面恢复后会按最新设置查找。只要同一页面仍请求此前加载过的样式表或脚本，它们稍后恢复时也会自动更新。每页最多监听 128 个文件，包括等待恢复的文件。

刷新会重新运行脚本，可能重置表单。点击 **Live** 或按 `Ctrl+Shift+R` 可暂停或恢复自动更新。用 `Alt+←` 和 `Alt+→` 在本地页面间后退和前进。标题栏显示当前文件，**Open in browser** 始终打开最初的文件。

预览支持 JavaScript，可加载页面同目录及子目录中的常用资源（不跟随符号链接，单个文件上限 64 MiB）。页面依赖 CDN 或上级目录资源时，点 **Open in browser** 或按 `Ctrl+O` 用系统浏览器打开原文件。Linux 原生预览使用 `/usr/bin/python3`，Debian/Ubuntu 上的可选依赖为 `python3-gi`、`gir1.2-gtk-3.0` 和 `gir1.2-webkit2-4.1`。预览组件不可用时，优先使用系统浏览器，最后交给 `xdg-open`。

| 操作 | 效果 |
| --- | --- |
| `h` | 按页查看文件、摘录、工具和导航快捷键。8 秒内再按一次翻页，停顿 8 秒后从第一页开始。 |
| `o` 或双击标签上的文件名 | HTML 打开网页预览。其他文件在原生侧栏预览，可选 **Open in default app**。 |
| `e` | 用 Vim9 编辑源码，包括 HTML、TSX 和 SVG。其他媒体仍用系统应用打开。 |
| 双击可见行号 | 用 Vim9 直接编辑该行。单击保留原本的预览操作。 |
| `f` | 打开文件所在目录。 |
| `y` | 复制 Markdown 引用，带绝对路径和识别到的行号，例如 `[app.rs:42-45](/work/app.rs#L42-L45)`。 |
| `x` | 复制带文件链接、行号和语言标记的 Markdown 代码块。 |
| `r` | 只复制源码，保留缩进并合并屏幕折行。 |
| `a` | 收集当前代码段，显示已收集数量，保持剪贴板不变。 |
| `i` | 核对合集，显示已收集数量或首个失效项的序号。 |
| `l`（小写 L） | 只复制合集中的 Markdown 链接，每行一个，带路径和行号。 |
| `w` | 按收集顺序复制所有链接和代码块。 |
| `0` | 复制合并后的 Markdown，标题仅含文件编号、文件名和行号，省去本机目录。 |
| `1`–`8` | 按收集顺序只复制指定的一段，标题省去本机目录。其他段落失效不影响复制。 |
| `9` | 原地合并同一文件内相邻或重叠的摘录，腾出空位。剪贴板保持不变。 |
| `n` | 在原文件中重新定位行号偏移的摘录，不写入剪贴板。 |
| `g` | 重新核对合集，移除所有内容已变或无法读取的摘录，保留其余摘录的顺序。 |
| `u` / `z` | 移除当前最后一段（不会撤销合并）/ 清空合集。 |
| `v` | 在当前文件打开 `:VimrcActions`，可搜索插件操作。 |
| `t` / `s` | 用 SimpleTree 定位当前文件，或用 SimpleFinderFiles 搜索项目文件。 |
| `b` / `d` | 用 SimpleGit 查看逐行提交记录，或对比当前文件与 HEAD。 |

五个插件快捷键和 `e` 采用相同的文件规则，沿用 `~/.vimrc`。缺少对应命令时仍可直接编辑。Git 视图需要已跟踪的文件。
Vim9 优先定位到高亮首行，临时标出可见的高亮范围。开始插入或切换文件时，标记自动消失。没有高亮时，滚动后定位到首个可见行号。
如果 Codex 标出了具体字符，Vim9 会在核对原文后跳到该列。窄栏隐藏行号时，滚动到首行右侧出现 `↑`。即使首行在文件中重复，`e` 和 `y` 也会用后续可见行核对位置。唯一匹配时直接定位到首行，底部带 `↓` 的未完折行也可用于定位。无法确认时由 Vim 自行恢复，`y` 只复制文件链接。

`x` 和 `r` 优先复制当前可见的高亮代码。没有高亮时，复制从首个可见行号开始的代码。窄栏隐藏行号时，如果高亮内容在文件里重复，会用可见的相邻行核对位置，只复制高亮部分。
既没有行号也没有高亮时，至少显示两个非空屏幕行，且可见内容须在原文中唯一匹配。在文件顶端，匹配须从第一行开始。
滚动后，确认首行右侧有 `↑`，并让首行从一条完整的非空代码行开始，即可用 `x`、`r` 复制或按 `a` 收集。若首行可能是折行的后半段，请加宽预览以显示行号。
复制前会核对本地 UTF-8 原文，文件上限为 1 MiB，选区上限为 256 个屏幕行和 64 KiB 源码。如果最后一行没显示完整、内容已变或路径指向符号链接，剪贴板保持不变。

**跨文件收集**　在实现文件和测试文件的预览中各按一次 `a`。想让 Codex 定位这两处代码时按 `l`，需要附上代码时按 `w`。两种格式都包含本地绝对路径，对外分享前请检查。
`a` 和 `x` 选取同一段代码。同一文件的不同范围可以分别加入，重复加入同一范围只会原位更新。合集最多 8 段，含链接、围栏和分隔符共 64 KiB。

**连续操作**　聚焦文件预览后，可以连按 `a`、`0` 收集并复制。连按 `a`、`z`、`l` 会先收集、再清空，最后因合集为空而保留剪贴板。
读取路径期间，后续的摘录快捷键按输入顺序等待。原预览恢复后才会继续处理。切换终端或前台进程会取消等待中的操作。通过路径视图打开编辑器或系统应用时，也会等原预览重新获得焦点。
同一选区连续按多次 `a` 时，首次成功摘录后会合并队列中紧接着的 `a`。如果中间按了 `z` 或 `u`，后面的 `a` 会重新读取。
搜索框和聊天输入框仍可正常输入这些字符。粘贴整串文字不会触发连按操作。

**快速输入后回车**　Codex CLI 0.179.0 可能把密集键入识别为粘贴，紧接着的回车会留在草稿里。先确认输入已显示、内容完整且尚未提交，再决定是否发送。
使用高速键盘或自动化输入时，可用 `codex -c disable_paste_burst=true` 启动单次会话。此选项会关闭 CLI 对连续字符的粘贴推断，未经括号粘贴协议标记的多行文本可能直接提交。粘贴多行内容时建议保留默认设置。

**减少重复上下文**　在同一文件里先收集第 8–10 行，再收集第 10–12 行。按 `0` 得到第 8–12 行，重叠的第 10 行只出现一次。按 `2` 仍能单独复制第 10–12 行。
`0` 按文件首次出现的顺序分组，组内按行号排列，只合并相邻或重叠的范围。分离的范围保持为独立代码块。不同目录中的同名文件用编号区分。执行 `g` 后保留的摘录按顺序重新编号。
数字键只省去标题中的目录。文件名和代码正文仍可能包含敏感信息，分享前请检查。

**腾出空位**　按 `9` 可将上例中的两段合成一个第 8–12 行的摘录。每组占用最早加入的位置，随后依次重新编号。中间有空档的范围仍分开保留。
任一段失效、合并后单段超过 256 行或合集超过 64 KiB 时，所有摘录保持原样。合并后按 `u` 会移除当前最后一段。想保留原编号时用 `0` 导出即可。

`0`、`l` 和 `w` 每次都会核对全部原文。任一段失效时，剪贴板保持不变。可等待文件恢复后按 `i` 复查，或在预览刷新后按 `a` 更新原范围。
例如在文件开头插入一行后，原来的第 42–45 行移到了第 43–46 行。先按 `n`，再按 `l` 或 `w` 复制。每段失效摘录都必须在原文件中按整行唯一匹配，纯空白段不参与迁移。任一段无法定位或两段指向同一范围时，整组合集保持原样。
只想保留仍有效的摘录时，按 `g` 再复制。`g` 也会移除暂时无法读取的摘录，只影响本终端内存里的合集，不修改文件。
合集按终端和前台 Codex 进程隔离。检查、清理和复制合集都不会切换当前预览。

用 `:q` 退出或 `:wq` 保存退出，回到原来的 Codex 会话。插件打开多个分窗时，保存后可用 `:qa` 一起退出。
Codex CLI 0.179.0 会在保存后自动刷新预览。读取路径会短暂切换到路径视图，只有 `y`、`x`、`r`、`l`、`w` 和 `0`–`8` 会写入剪贴板，不会自动粘贴或发送。

`codex --no-alt-screen` 可将会话输出保留在主屏历史中。用 `JTERM_AGENT_SCROLLBACK=1` 启动 Forge 后，
新 Codex 会话、任务终端和恢复的会话默认使用这个模式。Claude 默认使用 classic renderer。
可拖动右侧滑轨向上阅读、向下回到最新输出。滚动范围受终端的 scrollback 容量限制。
运行中的 Codex / Claude 主屏会话也可按 `PageUp` / `PageDown` 翻阅，或用滚轮、触控板和滑轨
定位。向上阅读时，后续输出不会抢回阅读位置。
这些快捷键只接管主屏中的交互会话；全屏编辑器、CLI 的全屏 transcript
和带修饰键的操作继续交给应用。
Codex 的主屏兼容入口仅加入子进程 PATH。用户自己的 alias/function 仍有优先权。
`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=0 claude` 可显式使用 Claude 全屏模式；
用 `JTERM_AGENT_SCROLLBACK=0` 启动 Forge 可关闭这些兼容设置。

使用底部输入栏时，主屏 Codex CLI 的 **活动摘要** 可展开查看最近的命令和输出。
多行草稿显示在 **CLI 输入** 区域，点击可继续在原会话输入。选择 **原始终端** 可查看终端保留的历史。
打开 `/` 命令菜单、`@` 补全或 `Ctrl+R` 历史搜索时，摘要会暂时隐藏，按 `Esc` 关闭菜单后可继续编辑草稿。
审批和编号选项直接在原始终端中处理。

Click the **Agent Workspace** heading in the sidebar to show or hide its conversations, filters, and tasks. The setting is saved as `agent_workspace_enabled` (default `true`); terminal navigation, active sessions, drafts, and background work stay in place.

Ordinary shared terminal panes offer **Detach terminal view** and **Reattach
terminal view**. Detaching releases the writable view while the same in-process
terminal actor continues draining its PTY and answering terminal queries. The
placeholder retains the pane and its shell; reattaching restores its current
screen. Closing a detached pane or window still uses normal process confirmation
and termination. This is view detachment within the running application, not a
persistent session across application exit. Read-only observers remain separate
from writable view authority.
