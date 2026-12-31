// 默认引用 WarrenQ-F1-Office GitHub Release 发布包，校验后剥层直接安装到 web/office/ 根目录；
// 显式给出 --source/--assets/--host 时仍可从独立组件源码构建 Rust 宿主。外部组件和编辑器缓存均只读。
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { closeSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readSync, readdirSync, realpathSync, renameSync, rmSync, rmdirSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
import { inflateRawSync } from "node:zlib";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const { values } = parseArgs({
  options: {
    source: { type: "string" },
    assets: { type: "string" },
    host: { type: "string" },
    test: { type: "boolean" },
    zip: { type: "string" },
    url: { type: "string" },
    sha256: { type: "string" },
    offline: { type: "boolean" },
  },
});
const here = realpathSync(fileURLToPath(new URL(".", import.meta.url)));
// 发布包内容直接放在 web/office/ 下，与 prepare.mjs、README.md、.cache 同级，不再套 dist/Addin/Office 层；
// 安装时只替换下面这几项内容，脚本、说明与下载缓存保持不动。
const out = here;
const contentEntries = ["index.html", "LICENSE.txt", "THIRD-PARTY-NOTICES.txt", "assets", "packages", "host"];
const cache = join(here, ".cache");
// office.1.0.1 发布包：内部统一为 Office/ 前缀，剥掉这一层即对应 web/office/ 的内容根；
// 包内宿主仅含 host/win-x64，故默认发布包流程只用于 win-x64，其他平台仍走源码构建。
const officeZipUrl = "https://github.com/openGildata/WarrenQ-F1-Office/releases/download/office.1.0.1/Office.zip";
const officeZipSha256 = "b3ac84de6aa01519fd831d77db8bf1b38aacf53b5c44f1addaaee4eb8d5e6ac0";
const officeZipCache = join(cache, "office.1.0.1-Office.zip");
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
function expectedOfficeSha256() {
  const raw = (values.sha256 || process.env.WQ_OFFICE_SHA256 || officeZipSha256).trim().toLowerCase();
  return ["skip", "none", "off"].includes(raw) ? null : raw;
}
function sha256File(path) {
  const hash = createHash("sha256");
  const fd = openSync(path, "r");
  try {
    const buf = Buffer.alloc(1024 * 1024);
    let read;
    while ((read = readSync(fd, buf, 0, buf.length, null)) > 0) hash.update(buf.subarray(0, read));
  } finally {
    closeSync(fd);
  }
  return hash.digest("hex");
}
function verifyOfficeZip(path) {
  const expected = expectedOfficeSha256();
  if (!expected) {
    console.warn("未校验 Office.zip 的 SHA256：" + path);
    return;
  }
  const actual = sha256File(path);
  if (actual !== expected) {
    throw new Error("Office.zip SHA256 不匹配，已拒绝使用。期望 " + expected + "，实际 " + actual + "（" + path + "）");
  }
}
function validateHostLayout(root) {
  const hosts = readdirSync(join(root, "host"));
  if (hosts.length !== 1 || hosts[0] !== rid) {
    throw new Error("请使用只含 host/" + rid + " 的 Office 构建目录，避免混入其他平台的程序。");
  }
  const bin = join(root, "host", rid);
  requireFile(join(bin, hostName));
  if (readdirSync(bin).length !== 1) throw new Error("Office 宿主目录应只包含 " + hostName + "。");
}
// 发布包新增顶层 Office/：按 index.html 所在层自动剥掉统一前缀，
// 解压后 Office/index.html 成为 web/office/ 根目录下的 index.html。
function zipTopPrefix(names) {
  if (names.includes("index.html")) return "";
  const entries = names.filter((name) => /^[^/]+\/index\.html$/.test(name));
  if (entries.length !== 1) throw new Error("Office.zip 结构不符合预期：未找到唯一的顶层 index.html。");
  return entries[0].slice(0, entries[0].length - "index.html".length);
}
function extractOfficeZip(zipPath, dest) {
  const buffer = readFileSync(zipPath);
  let eocd = -1;
  for (let i = buffer.length - 22; i >= Math.max(0, buffer.length - 22 - 65535); i--) {
    if (buffer.readUInt32LE(i) === 0x06054b50) { eocd = i; break; }
  }
  if (eocd < 0) throw new Error("Office.zip 缺少中央目录，文件可能不完整。");
  const total = buffer.readUInt16LE(eocd + 10);
  const cdOffset = buffer.readUInt32LE(eocd + 16);
  if (total === 0xffff || cdOffset === 0xffffffff) throw new Error("Office.zip 使用了 ZIP64，当前脚本不支持。");
  const entries = [];
  let offset = cdOffset;
  for (let i = 0; i < total; i++) {
    if (buffer.readUInt32LE(offset) !== 0x02014b50) throw new Error("Office.zip 中央目录已损坏。");
    const flags = buffer.readUInt16LE(offset + 8);
    const method = buffer.readUInt16LE(offset + 10);
    const compressed = buffer.readUInt32LE(offset + 20);
    const size = buffer.readUInt32LE(offset + 24);
    const nameLen = buffer.readUInt16LE(offset + 28);
    const extraLen = buffer.readUInt16LE(offset + 30);
    const commentLen = buffer.readUInt16LE(offset + 32);
    const localOffset = buffer.readUInt32LE(offset + 42);
    if (flags & 0x1) throw new Error("Office.zip 包含加密文件，当前脚本不支持。");
    if (compressed === 0xffffffff || size === 0xffffffff || localOffset === 0xffffffff) {
      throw new Error("Office.zip 使用了 ZIP64，当前脚本不支持。");
    }
    entries.push({ name: buffer.toString("utf8", offset + 46, offset + 46 + nameLen), method, compressed, size, localOffset });
    offset += 46 + nameLen + extraLen + commentLen;
  }
  const prefix = zipTopPrefix(entries.map((entry) => entry.name));
  const root = resolve(dest);
  mkdirSync(dest, { recursive: true });
  let count = 0;
  for (const entry of entries) {
    if (entry.name.endsWith("/")) continue;
    if (prefix && !entry.name.startsWith(prefix)) throw new Error("Office.zip 存在顶层 " + prefix + " 之外的文件：" + entry.name);
    const rel = prefix ? entry.name.slice(prefix.length) : entry.name;
    const parts = rel.split("/").filter((part) => part.length > 0);
    if (!parts.length || parts.includes("..")) throw new Error("Office.zip 包含不安全路径：" + entry.name);
    const target = resolve(join(dest, ...parts));
    if (target !== root && !target.startsWith(root + sep)) throw new Error("Office.zip 存在越界路径：" + entry.name);
    if (buffer.readUInt32LE(entry.localOffset) !== 0x04034b50) throw new Error("Office.zip 本地文件头已损坏：" + entry.name);
    const dataStart = entry.localOffset + 30 + buffer.readUInt16LE(entry.localOffset + 26) + buffer.readUInt16LE(entry.localOffset + 28);
    const data = buffer.subarray(dataStart, dataStart + entry.compressed);
    let content;
    if (entry.method === 0) content = Buffer.from(data);
    else if (entry.method === 8) content = inflateRawSync(data, entry.size ? { maxOutputLength: entry.size } : undefined);
    else throw new Error("Office.zip 文件使用了不支持的压缩方式 " + entry.method + "：" + entry.name);
    if (content.length !== entry.size) throw new Error("Office.zip 文件大小不符：" + entry.name);
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, content);
    count++;
  }
  if (!count) throw new Error("Office.zip 中没有可安装的文件。");
}
async function downloadOfficeZip(url) {
  mkdirSync(cache, { recursive: true });
  const partial = join(cache, "Office.zip.partial");
  rmSync(partial, { force: true });
  let response;
  try {
    response = await fetch(url, { redirect: "follow" });
  } catch (error) {
    throw new Error("下载 Office 发布包失败 " + url + "：" + (error && error.message ? error.message : String(error)));
  }
  if (!response.ok) throw new Error("下载 Office 发布包失败 " + url + "：HTTP " + response.status);
  if (!response.body) throw new Error("下载 Office 发布包失败 " + url + "：响应没有内容。");
  writeFileSync(partial, Buffer.from(await response.arrayBuffer()));
  try {
    verifyOfficeZip(partial);
  } catch (error) {
    rmSync(partial, { force: true });
    throw error;
  }
  if (url === officeZipUrl) {
    renameSync(partial, officeZipCache);
    return officeZipCache;
  }
  return partial;
}
async function resolveOfficeZip() {
  const downloadUrl = values.url || process.env.WQ_OFFICE_URL || officeZipUrl;
  const local = values.zip || process.env.WQ_OFFICE_ZIP;
  if (local && /^https?:\/\//i.test(local)) return downloadOfficeZip(local);
  if (local) {
    const path = resolve(local);
    if (!existsSync(path)) throw new Error("指定的 Office.zip 不存在：" + path);
    verifyOfficeZip(path);
    // 本地包与钉定版本一致时顺手填缓存，后续无参构建可直接离线复用。
    if (expectedOfficeSha256() === officeZipSha256 && downloadUrl === officeZipUrl) {
      try {
        mkdirSync(cache, { recursive: true });
        if (!existsSync(officeZipCache)) copyFileSync(path, officeZipCache);
      } catch (error) {
        console.warn("填充 Office.zip 缓存失败，将继续使用指定文件：" + (error && error.message ? error.message : String(error)));
      }
    }
    return path;
  }
  if (downloadUrl === officeZipUrl && existsSync(officeZipCache)) {
    try {
      verifyOfficeZip(officeZipCache);
      return officeZipCache;
    } catch (error) {
      console.warn((error && error.message ? error.message : String(error)) + " 将重新下载。");
      rmSync(officeZipCache, { force: true });
    }
  }
  const offline = values.offline || ["1", "true", "yes"].includes((process.env.WQ_OFFICE_OFFLINE || "").toLowerCase());
  if (offline) throw new Error("离线模式下没有可用的 Office.zip 缓存，请先在有网络时运行一次，或用 --zip 指定本地 Office.zip。");
  return downloadOfficeZip(downloadUrl);
}
function cleanupLegacyOfficeDir() {
  const legacy = join(here, "dist", "Addin", "Office");
  if (!existsSync(legacy)) return;
  try {
    rmSync(legacy, { recursive: true, force: true });
    for (const dir of [join(here, "dist", "Addin"), join(here, "dist")]) {
      try { rmdirSync(dir); } catch { /* 非空时保留 */ }
    }
    console.log("已清理旧 Office 目录 " + legacy);
  } catch (error) {
    console.warn("清理旧 Office 目录失败，已忽略（可手动删除 " + legacy + "）：" + (error && error.message ? error.message : String(error)));
  }
}
// next 已组装并校验完毕：把旧内容项移入 previous 备份，再把新内容项移入 web/office/；
// 任一步失败都回滚旧内容。prepare.mjs、README.md、.cache 不在 contentEntries 内，始终不动。
function installPreparedContent(temp, next, successLog) {
  const previous = join(temp, "previous");
  const backedUp = [];
  const installed = [];
  try {
    mkdirSync(previous, { recursive: true });
    for (const name of contentEntries) {
      const from = join(out, name);
      if (!existsSync(from)) continue;
      renameSync(from, join(previous, name));
      backedUp.push(name);
    }
    for (const name of contentEntries) {
      const from = join(next, name);
      if (!existsSync(from)) continue;
      renameSync(from, join(out, name));
      installed.push(name);
    }
    console.log(successLog);
    cleanupLegacyOfficeDir();
  } catch (error) {
    for (const name of installed) {
      try { rmSync(join(out, name), { recursive: true, force: true }); } catch { /* 回滚尽力而为 */ }
    }
    for (const name of backedUp) {
      try { renameSync(join(previous, name), join(out, name)); } catch (rollbackError) {
        console.warn("回滚 Office 内容失败 " + name + "：" + (rollbackError && rollbackError.message ? rollbackError.message : String(rollbackError)));
      }
    }
    throw error;
  } finally {
    cleanup(temp);
  }
}
function installOfficeFromZip(zipPath) {
  // 先剥层解压到旁边并校验，失败时不破坏上一次的可用产物。
  const temp = temporaryDirectory(dirname(out));
  const next = join(temp, "new");
  try {
    extractOfficeZip(zipPath, next);
    validateAssets(next);
    validateHostLayout(next);
  } catch (error) {
    cleanup(temp);
    throw error;
  }
  installPreparedContent(temp, next, "已安装 Office 组件 " + out + "（来源 " + zipPath + "）");
}
// 同事可以直接使用本版本已构建好的 web/office 内容，在没有独立组件源码时复用。
// 默认引用 office.1.0.1 发布包（开发与生产构建一致）；包内只有 win-x64 宿主，其他平台继续走下方源码构建。
// 显式给出 --source/--assets/--host/--test 时保留原源码构建入口，供独立组件联调。
const explicitBuild = Boolean(prebuilt || values.source || process.env.WQ_OFFICE_SOURCE || assets || values.test);
if (!explicitBuild && rid === "win-x64") {
  const forceZip = Boolean(values.zip || process.env.WQ_OFFICE_ZIP || values.url || process.env.WQ_OFFICE_URL);
  let zipPath;
  try {
    zipPath = await resolveOfficeZip();
  } catch (error) {
    if (forceZip) throw error;
    // 网络不可用时保留同事间复用已拼好 web/office 内容的旧流程；校验不通过则抛出原始下载错误，不静默使用残缺产物。
    try {
      validateAssets(out);
      validateHostLayout(out);
    } catch {
      throw error;
    }
    console.warn("无法获取 Office 发布包，已复用本地组件 " + out + "：" + (error && error.message ? error.message : String(error)));
    console.log("复用本地 Office 组件 " + out);
    process.exit(0);
  }
  installOfficeFromZip(zipPath);
  process.exit(0);
}
if (!prebuilt && !values.source && !process.env.WQ_OFFICE_SOURCE && !assets && !values.test &&
    !existsSync(join(source, "host-rust", "Cargo.toml"))) {
  validateAssets(out);
  // 复用目录会被安装包整体复制，只检查，不删除同事提供的文件。
  validateHostLayout(out);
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
// 先在旁边组装并校验，失败时不破坏上一次的可用产物；校验通过后只替换 web/office/ 下的内容项。
const temp = temporaryDirectory(dirname(out));
const next = join(temp, "new");
try {
  const bin = join(next, "host", rid);
  mkdirSync(bin, { recursive: true });
  copyFileSync(host, join(bin, hostName));
  for (const item of [...files, "assets", sdk]) {
    cpSync(join(editor, item), join(next, item), { recursive: true, filter: (path) => !path.endsWith(".d.ts") });
  }
  validateAssets(next);
  validateHostLayout(next);
} catch (error) {
  cleanup(temp);
  throw error;
}
installPreparedContent(temp, next, "已准备本地 Office 组件 " + out);
