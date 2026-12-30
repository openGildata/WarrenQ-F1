# 聊天产物和 Office

## 本地运行

使用本版本已构建好的 `Addin/Office` 时，保留整个目录结构，放到 `web/office/dist/Addin/Office`。之后沿用项目的开发启动方式。也可以将 `Addin` 放到 `codex-web-server.exe` 所在目录。正式版只读取程序旁的文件，首次预览不下载组件。

从独立的 WarrenQ-F1 Office 组件重新构建时，在仓库根目录运行以下命令。构建脚本把 Rust 宿主源码复制到本项目的临时目录，使用独立的 Cargo 锁文件和构建缓存。

```powershell
node web/office/prepare.mjs --test --source "<组件目录>\Source" --assets "<已组装的编辑器目录>"
```

- `--source` 指向包含 `host-rust` 的目录，可用 `WQ_OFFICE_SOURCE` 指定。默认查找当前用户桌面上的 `WarrenQ-F1-Office/Source`。
- `--assets` 指向包含 `index.html`、`assets`、`packages/onlyoffice/9.4.0-ce` 和两份许可声明的目录。可用 `WQ_OFFICE_ASSETS` 或 `OfficeAssetsDir` 指定。
- `--host` 或 `WQ_OFFICE_HOST` 可以指定已经编译好的同平台 Rust 宿主，跳过本次宿主编译。
- 不提供独立组件源码时，打包脚本会检查并复用本版本已有的 `web/office/dist/Addin/Office`。不要把编辑器资源、构建缓存或发布包提交到源码库。

## Windows 发布

在项目根目录使用 `web-build-tauri-prod.bat` 生成正式安装包和便携版，`web-build-tauri.bat` 生成测试环境版本，`web-build-prod.bat` 沿用原有浏览器启动方式。两个桌面打包入口通过 `src-tauri/tauri.office.conf.json` 增加安装资源。便携版需要一起分发整个输出目录。

```text
codex-web-server.exe
dist/
Addin/Office/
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
