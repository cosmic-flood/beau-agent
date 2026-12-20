# Windows 划词翻译

用 Rust 和 Windows 原生接口编写的托盘应用。在浏览器、编辑器或文档里选中文字，点击 **Translate**，就在原窗口旁边看译文。选中英文时，还可以在译文下方检查原句的语法和用词。

<img src="assets/preview.png" width="368" alt="译文浮窗的底部有 Correct my English、重译和复制译文三个按钮">

## 开始使用

1. 从 Git 仓库下载的源码不含可执行文件，请先按[从源码构建](#从源码构建)生成程序。在 Windows x64 上双击 `dist/Translator.exe`，右下角的系统托盘会出现绿色翻译图标。
2. 在其他软件中拖选文字或双击选词，点击浮出的 **Translate**。单纯选中文字不会调用 Codex。
3. 没出现按钮时，保持选中并按 **Ctrl + Alt + T**，松开按键后等待译文。用键盘选中文字时也可以这样操作。
4. 开始翻译后，点击其他窗口、切换软件、滚动或按 **Esc** 都会保留浮窗。翻译过程中只有点击浮窗里的 **取消** 才会中止并收起。译文或错误提示会保留到你手动关闭。
5. 鼠标滚轮可查看长译文，点击 **复制译文** 可以复制完整结果。点右上角的 **×** 关闭后，就可以翻译下一段。

翻译浮窗打开期间，重新划词或按 **Ctrl + Alt + T** 不会替换当前内容。左键点击托盘图标会再次显示当前翻译，右键修改的模型、推理强度和目标语言会在下一段生效。尚未开始翻译时，点击别处或按 **Esc** 仍可收起 **Translate** 小按钮。

默认译为简体中文。右键托盘图标可以切换至英文或关闭自动弹出。语言和自动弹出开关仅在本次运行期间生效。程序不修改开机启动项或浏览器配置。

## 纠正英文

选中英文并完成翻译后，点击译文左下角的 **Correct my English**。只要原文包含英文字母，按钮就会出现。程序会用本次翻译的模型和推理强度，再调用一次 Codex 检查**原文**的语法、拼写、标点和措辞，尽量保留原意和语气。

<img src="assets/correction.png" width="368" alt="原句 She go to school every day. 纠正为 She goes to school every day.">

- 点击 **复制英文** 可复制完整的纠正结果，原软件里的文字保持不变。结果与原文相同时，标题会显示 **英文无需修改**。
- 点击 **返回译文** 会回到原来的阅读位置。再点 **查看纠正** 可直接查看上次的结果，无需再次调用 Codex。重译或关闭浮窗会清除本次纠正结果。
- 等待时点 **取消纠正** 可以停止请求并返回译文。如果纠正失败，可以选择 **重试纠正** 或 **返回译文**。

## 退出或收起

- **退出应用**　左键点击绿色「文/A」托盘图标，再点面板左下角的 **退出应用**。也可以右键点击图标，选择菜单底部的 **退出划词翻译**。退出后会移除图标并释放快捷键。
- **收起到托盘**　点面板右下角的 **收起到托盘** 或右上角的 **×**，划词翻译会继续在后台运行。
- **找不到图标时**　点击任务栏右下角的 **∧** 查看隐藏图标，或再次双击 `dist/Translator.exe` 打开现有面板。程序只运行一个实例。

## 选择模型和推理强度

1. 右键绿色托盘图标，展开 **模型**，选择要使用的模型，例如 `gpt-6.2-sol`。
2. 再次右键托盘图标，展开 **推理强度**，选择常用档位。翻译整段文字时可以先试 **High**。勾号标出已保存的选择。
3. 直接点击 **Translate** 或按 **Ctrl + Alt + T** 会使用当前设置。左键点击托盘图标可查看设置，翻译结果下方会显示本次使用的模型和推理强度。

<img src="assets/prompt.png" width="144" alt="Translate 按钮右侧的小箭头可选择本段的推理强度">

**只想给某一段换档时**，点击 **Translate 右侧的小箭头**，在菜单里选档即可翻译。已经拿到译文时，点击 **重译** 再选档即可用原文重新翻译，无需再次划词。每次选档翻译或重译都会单独调用一次 Codex，取消菜单不会发起请求。这两种临时选择都不会改变下一段的常用设置。

例如，本机的 `gpt-6.2-sol` 可以选 **Light**（`low`）、**Medium**、**High**、**Extra High**（`xhigh`）和 **Max**。选择 **模型默认** 会取消强度覆盖，让 CLI 自行决定。括号里显示模型列表给出的默认档位。应用依据模型支持的[推理强度](https://learn.chatgpt.com/docs/config-file/config-reference#model_reasoning_effort)提供选项，保留单次翻译模式，不启用 [Ultra 的任务委派或 Persistent 的持续任务](https://learn.chatgpt.com/docs/models)。模型选择为 **Codex 默认** 时，菜单只提供可见模型共有的档位。

程序按模型分别记住常用档位，并将其与上次选择的模型一起保存到 `%LOCALAPPDATA%\BeauTranslator\settings.json`。升级前保存的模型仍然有效，首次设置强度前跟随模型默认值。切换模型或重启后会恢复对应选择。如果保存的档位已不在该模型的可用列表中，本次使用模型默认值。该设置只影响划词翻译，不写入 Codex 的全局配置，也不保存选区或译文。

每次打开右键菜单时，程序会读取 Codex 本地模型缓存中的可见文本模型。没有缓存时，程序会在后台用 [`codex debug models --bundled`](https://developers.openai.com/codex/cli/reference/) 读取 CLI 内置列表。内置模型能否使用取决于账号权限。如果上次选的模型已经不可用，请在菜单中换一个或选择 **Codex 默认**。

## 本机 Codex CLI

需要已登录且可从 PATH 启动的 Codex CLI。本机验证版本为 `codex-cli 0.179.0`。可在 PowerShell 中检查环境。

```powershell
codex --version
codex login status
```

如未登录，运行 `codex login`。程序支持 PATH 中的 `codex.exe`，也支持 Windows 上 npm 安装的 `@openai/codex`，后者需能找到 `node.exe`。更改 PATH 后请重启程序。

翻译或纠正英文时，应用通过标准输入将选区交给 [Codex CLI 的非交互模式](https://developers.openai.com/codex/noninteractive/)。CLI 在单独的临时工作目录里使用只读沙箱、临时会话及已保存的登录状态，跳过用户配置，并关闭命令执行、联网搜索、插件等工具。调用默认会联网并使用你的 Codex 额度。应用不记录翻译或纠正历史，不应选取或提交敏感信息。

## 选区和剪贴板

- 自动模式通过 [Windows UI Automation](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-textpattern-overview) 读取选区，不模拟按键。遇到系统标识为密码的控件时会跳过。
- 按快捷键时先直接读取选区。如果读不到，程序会备份剪贴板，向前台应用发送一次 `Ctrl + C`，只接受来自目标进程的新内容，再尝试恢复原剪贴板。如果其他进程抢先更新剪贴板，程序会放弃读取和恢复。
- 备份总量上限为 32 MiB，支持常见文本、HTML、RTF、位图、PNG 和文件列表。专有格式和剪贴板历史无法保证还原。重要剪贴板内容请先另存。某些编辑器在没有选区时会复制当前行，按快捷键前请确认已选中文字。
- 程序会跳过传统控制台和 Windows Terminal 主窗口的模拟复制，避免中断命令。图片、扫描件、部分远程桌面和高权限应用可能无法读取或复制文字。本版不含 OCR。
- 单次上限为 8,000 个 UTF-16 代码单元，翻译和英文纠正每次最多等待 90 秒。若快捷键已被占用，启动页会提示。

## 从源码构建

使用 Rust MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。在本目录运行以下命令。更新运行中的程序前，请先通过托盘菜单退出。

```powershell
cargo build --release --locked
New-Item -ItemType Directory -Force -Path .\dist | Out-Null
Copy-Item -LiteralPath .\target\release\translator.exe -Destination .\dist\Translator.exe
```

在 Windows 桌面运行以下检查。剪贴板恢复和冲突处理使用内存数据，界面测试创建自己的临时编辑框。

```powershell
cargo fmt --all -- --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked
cargo test --release --locked native_ -- --ignored --test-threads=1
```

以下两项可选测试会调用已登录的 Codex CLI，分别翻译一段固定样文和纠正一个英文例句。可通过两个测试专用环境变量指定模型和推理强度。

```powershell
$env:TRANSLATOR_TEST_MODEL = 'gpt-6.2-sol'
$env:TRANSLATOR_TEST_EFFORT = 'high'
cargo test --release --locked real_ -- --ignored --nocapture --test-threads=1
```
