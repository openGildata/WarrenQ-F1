// 只在本项目的构建目录编译独立 Rust 服务，外部组件和编辑器缓存均只读。
import { execFileSync } from "node:child_process";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const { values } = parseArgs({
  options: {
    source: { type: "string" },
    assets: { type: "string" },
    host: { type: "string" },
    test: { type: "boolean" },
  },
});
const here = realpathSync(fileURLToPath(new URL(".", import.meta.url)));
const out = join(here, "dist", "Addin", "Office");
const cache = join(here, ".cache");
const os = { win32: "win", darwin: "osx", linux: "linux" }[process.platform];
if (!os || !["x64", "arm64"].includes(process.arch)) throw new Error("当前平台没有 Office 宿主。");
const rid = os + "-" + process.arch;
const source = resolve(values.source || process.env.WQ_OFFICE_SOURCE ||
  join(homedir(), "Desktop", "WarrenQ-F1-Office", "Source"));
const hostName = "WarrenQ.Office.Host" + (os === "win" ? ".exe" : "");
const prebuilt = values.host || process.env.WQ_OFFICE_HOST;
const assets = values.assets || process.env.WQ_OFFICE_ASSETS;
const editor = assets || [
  process.env.OfficeAssetsDir,
  join(source, "..", "out", "Office"),
  process.env.LOCALAPPDATA && join(process.env.LOCALAPPDATA, "WarrenQ-Office", "Editor", "9.4.0-129.20261222"),
  join(source, "preview", "bin", "Debug", "net10.0", "Office"),
].find((dir) => dir && existsSync(join(dir, "index.html")));

function requireFile(path) {
  const entry = statSync(path, { throwIfNoEntry: false });
  if (!entry?.isFile() || !entry.size) throw new Error("缺少 Office 文件 " + path);
}
function temporaryDirectory(parent) {
  mkdirSync(parent, { recursive: true });
  if (realpathSync(parent) !== parent) throw new Error("Office 构建目录不能指向其他位置。");
  return mkdtempSync(join(parent, ".office-"));
}
function cleanup(temp) {
  const path = realpathSync(temp);
  if (path !== temp || ![cache, dirname(out)].includes(dirname(path))) {
    throw new Error("临时目录已发生变化，未清理。");
  }
  rmSync(path, { recursive: true, force: true });
}
const sdk = "packages/onlyoffice/9.4.0-ce";
const files = ["index.html", "LICENSE.txt", "THIRD-PARTY-NOTICES.txt"];
function validateAssets(root) {
  for (const name of [...files, sdk + "/x2t/x2t.js", sdk + "/x2t/x2t.wasm",
    sdk + "/web-apps/apps/api/documents/api.js", sdk + "/web-apps/apps/api/documents/preload.html",
    ...["documenteditor", "spreadsheeteditor", "presentationeditor"].map(
      (app) => sdk + "/web-apps/apps/" + app + "/main/index.html"),
    ...["word", "cell", "slide"].map((kind) => sdk + "/sdkjs/" + kind + "/sdk-all-min.js"),
  ]) requireFile(join(root, name));
  const html = readFileSync(join(root, "index.html"), "utf8");
  const entries = [...html.matchAll(/(?:src|href)="\.\/(assets\/[\w.-]+)"/g)];
  if (entries.length < 2) throw new Error("Office 编辑器入口无效。");
  for (const [, file] of entries) requireFile(join(root, file));
  for (const dir of ["fonts", "x2t-fonts"]) {
    if (!readdirSync(join(root, sdk, dir)).length) throw new Error("缺少 Office 字体 " + dir);
  }
  if (!readdirSync(join(root, "assets")).some((name) => /^x2t\.worker-.*\.js$/.test(name))) {
    throw new Error("缺少 Office 转换器工作线程。");
  }
}
// 同事可以直接使用本版本已构建好的 Addin/Office，在没有独立组件源码时复用。
if (!prebuilt && !values.source && !process.env.WQ_OFFICE_SOURCE && !assets && !values.test &&
    !existsSync(join(source, "host-rust", "Cargo.toml"))) {
  validateAssets(out);
  // 复用目录会被安装包整体复制，只检查，不删除同事提供的文件。
  const hosts = readdirSync(join(out, "host"));
  if (hosts.length !== 1 || hosts[0] !== rid) {
    throw new Error("请使用只含 host/" + rid + " 的 Office 构建目录，避免混入其他平台的程序。");
  }
  const bin = join(out, "host", rid);
  requireFile(join(bin, hostName));
  if (readdirSync(bin).length !== 1) throw new Error("Office 宿主目录应只包含 " + hostName + "。");
  console.log("复用本地 Office 组件 " + out);
  process.exit(0);
}
if (!editor) throw new Error("请用 --assets 指定 WarrenQ-F1 Office 社区版编辑器目录。");
validateAssets(editor);

const exe = "warrenq-office-host" + (process.platform === "win32" ? ".exe" : "");
let host = prebuilt;
if (!host) {
  const src = join(source, "host-rust");
  requireFile(join(src, "Cargo.lock"));
  const build = temporaryDirectory(cache);
  try {
    for (const item of ["Cargo.toml", "Cargo.lock", "src", "resources"]) {
      cpSync(join(src, item), join(build, item), { recursive: true });
    }
    const cargo = (args) => execFileSync("cargo", [...args, "--locked"], {
      cwd: build, stdio: "inherit", env: { ...process.env, CARGO_TARGET_DIR: join(cache, "target") },
    });
    if (values.test) cargo(["test"]);
    cargo(["build", "--release"]);
  } finally {
    cleanup(build);
  }
  host = join(cache, "target", "release", exe);
}
requireFile(host);
// 先在旁边组装并校验，失败时不破坏上一次的可用产物。
const temp = temporaryDirectory(dirname(out));
const next = join(temp, "new");
const previous = join(temp, "previous");
try {
  const bin = join(next, "host", rid);
  mkdirSync(bin, { recursive: true });
  copyFileSync(host, join(bin, hostName));
  for (const item of [...files, "assets", sdk]) {
    cpSync(join(editor, item), join(next, item), { recursive: true, filter: (path) => !path.endsWith(".d.ts") });
  }
  validateAssets(next);
  if (existsSync(out)) {
    if (realpathSync(out) !== out) throw new Error("Office 输出目录不能指向其他位置。");
    renameSync(out, previous);
  }
  try {
    renameSync(next, out);
  } catch (error) {
    if (existsSync(previous)) renameSync(previous, out);
    throw error;
  }
  console.log("已准备本地 Office 组件 " + out);
} finally {
  if (existsSync(out) || !existsSync(previous)) cleanup(temp);
}
