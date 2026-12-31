# WarrenQ F1

English · [简体中文](./README.zh-CN.md)

**Start with a question. See where the research takes you.**

What moved the market today? What stands out in a company’s latest results? Bring a question and the files you’re working with. In one session, you can go from a spreadsheet or a company announcement to a research brief you can edit, share, and return to.

WarrenQ F1 is an open-source workspace where you can run AI agents for finance. Use it in your browser or on your Windows desktop.

[Product website](https://openGildata.github.io/WarrenQ-F1/en/) · [Features](#what-you-can-do) · [Quick start](#quick-start-from-source) · [Windows desktop](#windows-desktop) · [Development](#architecture-and-development)

![WarrenQ F1 workspace preview](./docs/images/warrenq-f1-workbench-en.svg)

> **⚠ Important Notice :**  
> This repository contains the open-source framework of WarrenQ F1. Please note that this framework is designed exclusively to work with Hundsun Gildata's proprietary data services. The public repository does not include the commercial data connectors necessary for production use. To deploy this framework in a production environment or access financial data, you must obtain a commercial license and data subscription from Hundsun Gildata.

## What you can do

- **Work with Office documents**

  Preview and edit Office documents in the Windows desktop workspace as you review your research.

- **Start your analysis with a question**

  Ask the question you’d put to a colleague. Look up market data, company financials, macroeconomic indicators, company announcements, or research reports. Explore what you find alongside the materials you already have.

- **Put the files you already have to work**

  Use `@` to bring a spreadsheet, a report, or a set of notes into the conversation. Pull out the figures that matter, compare what your sources say, and ask the next question with the evidence still in front of you.

- **Bring your findings together with less manual work**

  As your analysis takes shape, use skills to bring your findings into a report, spreadsheet, chart, or presentation. You can review the steps, edit and share the files, and pick up the conversation when a new question comes up.

- **Let routine work run on your schedule**

  Whether you track company announcements each day or prepare a weekly market brief, you can set a schedule for the task. Review the results after each run, or run it on demand when you need an update. You can also connect WeChat, WeCom, or Feishu to your workflow by configuring the corresponding channel.

- **Bring in the expertise your task calls for**

  Choose a research expert when you want a specialist’s perspective. For everyday questions, the agent draws on the tools and skills available. You can also add your own local skills so a method that worked well once is ready for the next task.

- **Make the workspace your own**

  Use WarrenQ F1 as it comes, or deploy it yourself and adapt it to the way you work, on your own or with a team. Explore the code, connect the models and tools you use, and build on the research methods you already trust.

## Open source and extensibility

The open-source release includes the workbench UI, the Codex-based agent runtime, and the WarrenQ sign-in and registration interfaces. Connect a Responses-compatible model, add local skills, or configure MCP servers in Settings.

The repository includes the Gildata financial query tools. You can install experts on demand from the WarrenQ expert catalog. The tools and profiles use the models, skills, and data services available to your account. See [NOTICE](./NOTICE) for the release scope and third-party notices.

## Quick start from source

### Prerequisites

- **Basic tools.** Git, Node.js 22 or later, and pnpm 10.34.5 as pinned in [package.json](./package.json).
- **Rust and build tools.** A Rust toolchain managed by rustup and native build tools for your platform. The workspace pins [Rust 1.95.0](./codex-rs/rust-toolchain.toml). On Windows, install the MSVC C++ Build Tools and Windows SDK.
- **WarrenQ account.** Use an existing account or choose **Register** on the workbench sign-in page. Sign-in is required in the browser and desktop workbenches, including with a custom model. Registration uses SMS verification.

### 1. Install dependencies

From the repository root, run the following commands.

```sh
pnpm install --frozen-lockfile
rustup toolchain install 1.95.0
```

### 2. Configure the service environment

Set the variables below in the terminals that will run the services. Use the endpoints for your authorized deployment and configure the web gateway and agent runtime for the same environment.

| Variable | Process | Purpose |
| --- | --- | --- |
| `GILDATA_LOGIN_ENV` | web gateway | Set to `production` for production accounts. Use `test` only with a test deployment you can access. |
| `GILDATA_BASE_URL` | Both | WarrenQ platform gateway base URL for registration, account information, and other shared APIs. Include the deployment path prefix. |
| `GILDATA_FRONT_BASE_URL` | Both | Service origin for the trading calendar and terminal APIs. |
| `GILDATA_AI_BASE_URL` | agent runtime | Gildata model gateway base URL, including the service prefix. The runtime appends `/responses`. |
| `GILDATA_COMP_AGENT_BASE_URL` | agent runtime | Base URL for the Gildata financial tool service, including `/comp-agent`, when provided by your deployment. |

Set `CODEX_WEB_SERVER_URL` for the agent runtime to the URL of the local web gateway, such as `http://127.0.0.1:21956`. The built-in Gildata tools use the gateway to access the signed-in session.

### 3. Start the agent runtime and web gateway

#### Terminal 1 · agent runtime

Open the first terminal in the repository root and enter the Rust workspace.

```sh
cd codex-rs
```

On Windows, build the sandbox helpers from this directory.

```sh
cargo build --locked -p codex-windows-sandbox --bins
```

Start the agent runtime from the same directory.

```sh
cargo run --locked -p codex-cli -- app-server --listen ws://127.0.0.1:18705 -c forced_login_method=api
```

#### Terminal 2 · web gateway

Open a second terminal in the repository root and run the following commands.

```sh
cd web/server
cargo +1.95.0 run --locked -- --dev --port 21956 --app-server-ws ws://127.0.0.1:18705
```

Development mode starts Vite automatically.

- **Open the workbench.** Go to [http://127.0.0.1:21956/](http://127.0.0.1:21956/) and sign in or register.
- **Check the gateway.** The gateway returns `ok` at [`/healthz`](http://127.0.0.1:21956/healthz).
- **Troubleshoot the connection.** If the page cannot connect to the agent, check the app-server logs in the first terminal.

### 4. Try a task

In the WarrenQ interface, add a workspace and select a directory on the machine running the agent. Select an available model, place a sample file in the workspace, and try the following prompt.

> Read the sample CSV in this workspace. Summarize the date range, key columns, and missing values, then generate a Markdown report.

To use your own model, open **Personal Center → Model Configuration**, add a Responses-compatible endpoint and model ID, supply credentials if required, and restart app-server.

## Windows desktop

The 1.1.0 Windows installer includes WarrenQ F1 Office. The component runs in a separate process and communicates through local service interfaces. Its source is maintained separately. See the [Office component documentation](https://github.com/openGildata/WarrenQ-F1-Office) for the required resources and build steps.

The Tauri shell embeds the same workbench and manages the agent runtime and web gateway as companion processes. Building the desktop app requires the Windows build tools above and the Microsoft Edge WebView2 Runtime. From the repository root, run the following commands.

```powershell
cargo install tauri-cli --version '^2' --locked
.\web-build-tauri-prod.bat
```

The production build script stages an NSIS installer and a portable build under `dist/tauri-prod/`. Start the portable build with the companion binaries and static assets beside `WarrenQ.exe`. The installer and portable build use the same WarrenQ sign-in and registration flow as the browser workbench.

## Architecture and development

The browser or Tauri desktop shell connects to the Rust web gateway. The gateway communicates with app-server using JSON-RPC over WebSocket.

| Directory | Contents |
| --- | --- |
| [`web/ui/`](./web/ui/) | React and TypeScript workbench, built with Vite |
| [`web/server/`](./web/server/) | Axum gateway, REST and WebSocket endpoints, scheduling, and messaging integrations |
| [`codex-rs/`](./codex-rs/) | Codex-based agent runtime, app-server, CLI, and sandbox |
| [`src-tauri/`](./src-tauri/) | Windows desktop shell and packaging |

To serve a static build, run `pnpm --dir web/ui build` from the repository root and start the gateway without `--dev`. The build outputs to `web/server/dist/`.

See the [Web architecture guide](./web/README.md) and [repository development guide](./AGENTS.md) for extension points and checks. If you change the app-server protocol, regenerate the checked-in TypeScript bindings with `pnpm --dir web/ui gen:protocol`. Run `python agents/scripts/check-all.py` to check the component maps after functional changes.

See [Privacy](./PRIVACY.md) for data flows and [Security](./SECURITY.md) to report a vulnerability privately.

## License and credits

WarrenQ F1 is built on [OpenAI Codex](https://github.com/openai/codex). The main project is licensed under [Apache License 2.0](./LICENSE).

The 1.1.0 Windows installer includes WarrenQ F1 Office, based on ONLYOFFICE Docs Community Edition. The modified ONLYOFFICE software is licensed under AGPL-3.0 with applicable additional terms. See the [Office component documentation](https://github.com/openGildata/WarrenQ-F1-Office) for licensing, modifications and corresponding source code.

See [F1 Releases](https://github.com/openGildata/WarrenQ-F1/releases) for the Office source matching your installer. See [NOTICE](./NOTICE) for third-party licenses and attribution and the [Trademark Policy](./TRADEMARK%20POLICY.md) for use of the WarrenQ name and branding.
