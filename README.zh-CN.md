# WarrenQ F1 开源版

简体中文 · [English](./README.md)

**WarrenQ F1，让金融灵感 即刻开工。**

[产品官网](https://openGildata.github.io/WarrenQ-F1/) · [主要功能](#主要功能) · [从源码快速开始](#从源码快速开始) · [Windows 桌面版](#windows-桌面版) · [架构与开发](#架构与开发)

![WarrenQ F1 工作台预览](./docs/images/warrenq-f1-workbench.svg)

> **⚠ 重要提示**  
> 本仓库包含 WarrenQ F1 的开源框架。请注意，该框架专为配合恒生聚源的专有数据服务而设计。公开仓库不包含生产环境使用所需的商业数据连接器。如需在生产环境中部署该框架或访问金融数据，您必须向恒生聚源取得商业许可并订阅相应的数据服务。

## 把金融问题，变成看得见的成果

查数据、读资料、做分析、写报告——把你的问题和文件交给 WarrenQ F1，让它帮你整理信息、分析数据，生成可查看、可编辑、可继续使用的工作成果。

从临时提问到日常研究，从一份表格到一份简报，WarrenQ F1 将分散的工作连接起来。支持浏览器和 Windows 桌面使用，也支持自行部署和扩展，让你的金融工作台按自己的需要生长。

## 主要功能

- **在工作台中处理 Office 文档**

  在 Windows 安装版中预览和编辑 Office 文档，核对研究成果并继续修改。

- **一句话，开启金融分析**

  行情、财务、宏观、公告、研报，用问题表达需求，让数据查询成为分析的起点。结合你的问题和工作区资料，把查到的信息整理成更方便使用的分析结果。

- **让文件里的信息，成为手边的答案**

  把表格、文档和资料放进工作区，提取重点、整理内容、对照分析，减少在文件之间反复查找和搬运。通过 `@` 引用文件，围绕同一项任务持续提问，让资料和分析留在一起。

- **从想法到成果，少一些手工拼接**

  不只得到一段回复，还能借助相应技能生成报告、表格、图表和演示材料，让分析结果更方便阅读、编辑与分享。执行过程与生成文件都可在工作台查看，已有对话也可以继续开展。

- **把例行工作，交给定时任务**

  需要每天整理的信息、定期生成的简报，可以提前安排，让重复的工作按计划开展。查看运行记录和产物，或按需手动执行；配置相应渠道后，还可通过微信、企业微信或飞书接入日常工作。

- **让专业能力，按需到位**

  用技能完成具体任务，主动选择专家开展专题分析。也可以加入自己的本地技能，让工作台逐步积累适合你的工作方法。专家由用户显性选择后启用，普通任务则由智能体根据问题调用可用工具和技能。

- **开源，让工作台更懂你的工作**

  自行部署、查看代码、接入模型与工具、扩展能力。既可以直接使用，也可以进一步打造属于自己或团队的金融工作台。

## 开放与扩展

WarrenQ F1 开放工作台界面、基于 Codex 的 Agent 运行时和 WarrenQ 登录注册接口。你可以接入兼容 Responses API 的模型和本地技能，也可以在设置中添加 MCP 服务。

仓库包含聚源金融问数工具。专家可通过 WarrenQ 专家智库按需安装。工具和专家可用的模型、技能和数据服务取决于账户权限与部署配置。开源范围和第三方许可见 [NOTICE](./NOTICE)。

## 从源码快速开始

### 准备环境

- **基础工具。** Git、Node.js 22 或更高版本，以及 [package.json](./package.json) 中锁定的 pnpm 10.34.5。
- **Rust 与编译工具。** 通过 rustup 管理的 Rust 工具链和对应平台的本地编译工具。仓库锁定 [Rust 1.95.0](./codex-rs/rust-toolchain.toml)。Windows 需要 MSVC C++ Build Tools 和 Windows SDK。
- **WarrenQ 账号。** 使用已有账号登录，或在工作台登录页选择**立即注册**，使用短信验证码完成注册。浏览器和桌面工作台均需登录 WarrenQ，使用自定义模型时也一样。

### 1. 安装依赖

在仓库根目录执行以下命令。

```sh
pnpm install --frozen-lockfile
rustup toolchain install 1.95.0
```

### 2. 配置服务环境

在用于启动服务的终端中设置以下变量。请使用已获授权的服务地址，并让 Web 网关和 Agent 运行时使用同一套环境。

| 环境变量 | 生效进程 | 用途 |
| --- | --- | --- |
| `GILDATA_LOGIN_ENV` | Web 网关 | 正式账号使用 `production`。有测试部署访问权限时可使用 `test`。 |
| `GILDATA_BASE_URL` | 两者 | WarrenQ 平台网关基址，供注册、账户信息和其他平台 API 使用，须包含部署所需的路径前缀。 |
| `GILDATA_FRONT_BASE_URL` | 两者 | 交易日历及终端接口使用的服务源地址。 |
| `GILDATA_AI_BASE_URL` | Agent 运行时 | 聚源模型网关基址，包含服务路径前缀。运行时会追加 `/responses`。 |
| `GILDATA_COMP_AGENT_BASE_URL` | Agent 运行时 | 部署提供聚源金融工具服务时使用的基址，包含 `/comp-agent`。 |

在 Agent 运行时将 `CODEX_WEB_SERVER_URL` 指向本地 Web 网关，例如 `http://127.0.0.1:21956`。内置聚源工具通过网关获取当前登录会话。

### 3. 启动 Agent 运行时和 Web 网关

#### 终端 1 · Agent 运行时

在仓库根目录打开第一个终端，进入 Rust 工作区。

```sh
cd codex-rs
```

如果使用 Windows，先在当前目录构建沙箱辅助程序。

```sh
cargo build --locked -p codex-windows-sandbox --bins
```

在同一目录启动 Agent 运行时。

```sh
cargo run --locked -p codex-cli -- app-server --listen ws://127.0.0.1:18705 -c forced_login_method=api
```

#### 终端 2 · Web 网关

打开第二个终端，从仓库根目录执行以下命令。

```sh
cd web/server
cargo +1.95.0 run --locked -- --dev --port 21956 --app-server-ws ws://127.0.0.1:18705
```

开发模式会自动启动 Vite。

- **打开工作台。** 访问 [http://127.0.0.1:21956/](http://127.0.0.1:21956/) 并登录或注册。
- **检查网关。** 访问 [`/healthz`](http://127.0.0.1:21956/healthz)，网关正常时会返回 `ok`。
- **排查连接。** 如果页面无法连接 Agent，请查看第一个终端中的 app-server 日志。

### 4. 试跑一个任务

在工作台添加工作区，选择 Agent 所在机器上的目录。选一个可用模型，并在工作区放一份样例文件来试跑。

> 读取当前工作区的样例 CSV，汇总日期范围、主要字段和缺失值，生成一份 Markdown 报告。

如果要接入自定义模型，在**个人中心 → 模型配置**中添加兼容 Responses API 的地址和模型标识，按需填写密钥，然后重启 app-server。

## Windows 桌面版

1.1.0 Windows 安装包随附 WarrenQ F1 Office 组件。组件作为独立进程运行，通过本地服务接口与工作台交互。Office 源码由独立仓库维护。自行构建时，请查阅[组件说明](https://github.com/openGildata/WarrenQ-F1-Office)，核对所需资源及构建步骤。

Tauri 桌面壳内嵌同一套工作台，并管理 Agent 运行时和 Web 网关两个子进程。构建桌面版需要上述 Windows 编译工具和 Microsoft Edge WebView2 Runtime。在仓库根目录执行以下命令。

```powershell
cargo install tauri-cli --version '^2' --locked
.\web-build-tauri-prod.bat
```

生产构建脚本将 NSIS 安装包和便携版输出到 `dist/tauri-prod/`。运行便携版时，请将配套的服务程序和静态资源放在 `WarrenQ.exe` 同目录下。桌面版与浏览器工作台使用同一套 WarrenQ 登录注册流程。

## 架构与开发

浏览器或 Tauri 桌面壳 → Rust Web 网关 → 通过 JSON-RPC WebSocket 连接 app-server。

| 目录 | 内容 |
| --- | --- |
| [`web/ui/`](./web/ui/) | 基于 React、TypeScript 和 Vite 的工作台 |
| [`web/server/`](./web/server/) | Axum 网关、REST 与 WebSocket 接口、定时调度和消息渠道 |
| [`codex-rs/`](./codex-rs/) | 基于 Codex 的 Agent 运行时、app-server、CLI 和沙箱 |
| [`src-tauri/`](./src-tauri/) | Windows 桌面壳与打包配置 |

如需托管静态构建产物，在仓库根目录运行 `pnpm --dir web/ui build`，再启动 Web 网关，省略 `--dev` 参数。构建产物位于 `web/server/dist/`。

扩展入口和验证流程见 [Web 架构说明](./web/README.md)及[仓库开发指引](./AGENTS.md)。修改 app-server 协议后，运行 `pnpm --dir web/ui gen:protocol` 重新生成已纳入版本管理的 TypeScript 类型。功能变更后运行 `python agents/scripts/check-all.py` 校验功能地图。

数据流向见[隐私说明](./PRIVACY.md)，漏洞请通过[安全报告渠道](./SECURITY.md)私下提交。

## 许可与致谢

WarrenQ F1 基于 [OpenAI Codex](https://github.com/openai/codex) 构建，主项目采用 [Apache License 2.0](./LICENSE)。

1.1.0 Windows 安装版随附的 WarrenQ F1 Office 文档组件基于 ONLYOFFICE Docs Community Edition 开发。修改后的 ONLYOFFICE 软件适用 AGPL-3.0 及相关附加条款。组件许可、修改说明及对应源码获取方式详见 [Office 组件说明](https://github.com/openGildata/WarrenQ-F1-Office)。

其他第三方组件的许可及版权归属详见 [NOTICE](./NOTICE)，WarrenQ 名称和品牌的使用规则见[商标政策](./TRADEMARK%20POLICY.md)。

请在 [F1 发布页](https://github.com/openGildata/WarrenQ-F1/releases) 选择与安装程序匹配的版本，按发行说明中的链接免费获取该版 Office 的完整对应源码。F1 仓库的自动源码快照不包含 Office 源码。
