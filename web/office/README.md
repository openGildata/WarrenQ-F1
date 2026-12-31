# 聊天产物和 Office

## 本地运行

默认引用 WarrenQ-F1-Office 的 `office.1.0.1` 发布包，开发和生产构建共用同一条路径：三个生产脚本（`web-build-prod.bat`、`web-build-tauri.bat`、`web-build-tauri-prod.bat`）无参运行 `node web/office/prepare.mjs`，两个 dev 脚本（`web-dev.bat`、`web-dev-tauri.bat`）在 UI dist 准备后同样无条件运行它，失败仅告警并继续启动（仅 Office 预览不可用），脚本下载发布包、校验 SHA256 后直接安装到 `web/office/` 目录下（`index.html`、`assets/`、`packages/`、`host/` 等与 `prepare.mjs`、`README.md` 同级，不再套 `dist/Addin/Office` 层），之后沿用项目的开发启动方式。桌面安装包与便携/生产包内同样压平，这些内容直接放到程序旁的 `Office/`，正式版只读取程序旁的文件，首次预览不下载组件。

- 发布包：<https://github.com/openGildata/WarrenQ-F1-Office/releases/download/office.1.0.1/Office.zip>，SHA256 `b3ac84de6aa01519fd831d77db8bf1b38aacf53b5c44f1addaaee4eb8d5e6ac0`（钉在 `web/office/prepare.mjs` 中，升级版本时同步改 URL 和哈希）。下载件缓存到 `web/office/.cache/office.1.0.1-Office.zip`，命中缓存后不再下载；`web/office/.cache` 与 `web/office/` 下解压出的内容（`index.html`、`assets/`、`packages/`、`host/`、两份许可证）均不提交到源码库，清单见同目录 `.gitignore`。不要把编辑器资源、构建缓存或发布包提交到源码库。首次升级到此布局时，脚本安装成功后会自动清理旧的 `web/office/dist/Addin/Office`。
- 包内层级：所有文件都在顶层 `Office/` 之下（`Office/index.html`、`Office/host/win-x64/WarrenQ.Office.Host.exe` 等）。脚本剥掉 `Office/` 前缀安装，解压结果直接落在 `web/office/{index.html,assets/,packages/,host/,LICENSE.txt,THIRD-PARTY-NOTICES.txt}`，不会出现 `Office/Office/` 双层嵌套；安装只替换这几项内容，不动 `prepare.mjs`、`README.md` 和 `.cache/`。
- 使用已下载的本地发布包时运行 `node web/office/prepare.mjs --zip "<Office.zip 路径>"`，例如 `C:\Users\<用户>\Downloads\Office.zip`；与钉定哈希一致的本地包会顺手填入 `.cache`，之后无参运行可直接离线复用。
- 可选参数与环境变量：`--url`/`WQ_OFFICE_URL` 改下载地址，`--sha256`/`WQ_OFFICE_SHA256` 改期望哈希（填 `skip` 可跳过校验，仅限临时联调），`--offline`/`WQ_OFFICE_OFFLINE=1` 只用缓存。新版本发布后按相同方式升钉：改 `prepare.mjs` 中的 URL、哈希和缓存文件名。
- 失败回退：无参运行时下载失败但已有的 `web/office/` 内容完整可用，会告警并复用该目录（保留同事间传成品的旧流程）；显式指定 `--zip` 后获取失败不回退。发布包内宿主只有 `win-x64`，故默认发布包流程只用于 win-x64；osx/linux 或需要联调 Rust 宿主时使用下面的源码构建。

### 从独立组件源码构建（其他平台与宿主联调）

从独立的 WarrenQ-F1 Office 组件重新构建时，在仓库根目录运行以下命令。构建脚本把 Rust 宿主源码复制到本项目的临时目录，使用独立的 Cargo 锁文件和构建缓存。

```powershell
node web/office/prepare.mjs --test --source "<组件目录>\Source" --assets "<已组装的编辑器目录>"
```

- `--source` 指向包含 `host-rust` 的目录，可用 `WQ_OFFICE_SOURCE` 指定。默认查找当前用户桌面上的 `WarrenQ-F1-Office/Source`。
- `--assets` 指向包含 `index.html`、`assets`、`packages/onlyoffice/9.4.0-ce` 和两份许可声明的目录。可用 `WQ_OFFICE_ASSETS` 或 `OfficeAssetsDir` 指定。
- `--host` 或 `WQ_OFFICE_HOST` 可以指定已经编译好的同平台 Rust 宿主，跳过本次宿主编译。
- 非 win-x64 且不提供独立组件源码时，打包脚本会检查并复用本版本已有的 `web/office/` 内容。

## Windows 发布

在项目根目录使用 `web-build-tauri-prod.bat` 生成正式安装包和便携版，`web-build-tauri.bat` 生成测试环境版本，`web-build-prod.bat` 沿用原有浏览器启动方式。两个桌面打包入口通过 `src-tauri/tauri.office.conf.json` 增加安装资源：该配置把 `web/office/` 下的六项内容（`index.html`、两份许可证、`assets/`、`packages/`、`host/`）显式映射到安装目录的 `Office/`，不会把 `prepare.mjs`、`README.md`、`.cache/` 打进安装包；三个构建脚本的便携/生产包复制段也按同一白名单把这六项拷到输出目录的 `Office/`。从旧版 `Addin/Office` 升级时，安装后钩子（`src-tauri/nsis/installer.nsh` 的 `NSIS_HOOK_POSTINSTALL`）会删除遗留的 `Addin/Office` 目录，避免约 319 MB 残留。便携版需要一起分发整个输出目录。

```text
codex-web-server.exe
dist/
Office/
  host/win-x64/WarrenQ.Office.Host.exe
  index.html
  assets/
  packages/onlyoffice/9.4.0-ce/
  LICENSE.txt
  THIRD-PARTY-NOTICES.txt
```

## 代码位置与行为

- `web/ui/src/pages/chat/ChatView.tsx` 和 `features/conversation/SessionFilesPanel.tsx` 只收集本次对话 `report_artifacts` 申报的本地产物。重复路径只出现在最新一轮已完成的消息下。
- `web/ui/src/features/artifacts` 管理右侧栏、标签、读写状态及文档通道。编辑时切换产物、关闭侧栏或切换对话会先尝试保存。取消会丢弃本次修改并重读磁盘。保存失败保留编辑状态。
- `web/server/src/handlers/documents` 按工作区、会话和申报清单校验文件。文档通道仅限本机。按需启动 Rust Office 子进程，同一侧栏多个标签共用一个编辑器页面。关闭连接时回收子进程。
- Word、Excel 工作簿和 PPT 使用本地 Office 编辑。CSV 通过同一表格组件只读预览，网关拒绝编辑和写回。旧版 XLS 无法按原格式导出时，组件可另存不覆盖已有文件的 XLSX 副本。文本、Markdown 支持 UTF-8 编辑。PDF 使用浏览器或 WebView2 内置阅读器，图片和静态 HTML 为只读预览。HTML 禁止脚本和外部资源。
- 单个文件最大 50 MB，可编辑文本最大 4 MB。文本写回保留 UTF-8 BOM 和常用换行格式。Office 和文本都会检测外部写入冲突。

## 验收

运行 `cargo test --locked --manifest-path web/server/Cargo.toml` 和 `npm --prefix web/ui run build`。发布后用全新浏览器会话阻断外网，依次打开 XLSX、DOCX、PPTX，编辑保存后重新读取文件。取消后应与编辑前逐字节一致。编辑期间用另一个程序改写原件，确认保存提示冲突且外部修改仍在。
