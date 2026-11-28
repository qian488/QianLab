const sourceLimit = 64 * 1024;
const bytecodeLimit = 16 * 1024 * 1024;
const manifestLimit = Math.ceil(bytecodeLimit / 3) * 4 + 1024;
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });
const fileLimits = new Map([["qian", sourceLimit], ["qbc", bytecodeLimit], ["qcart", manifestLimit]]);

function normalizeTitle(title) {
  return Array.from(title.trim()).slice(0, 80).join("") || "未命名游戏";
}

function decodeBytecode(base64) {
  if (typeof base64 !== "string" || !base64 || base64.length % 4 !== 0 ||
      /[^A-Za-z0-9+/]/.test(base64.replace(/={1,2}$/, ""))) {
    throw new Error("卡带字节码必须采用 Base64 编码。");
  }
  const bytes = Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
  if (bytes.length > bytecodeLimit) throw new Error("QBC 字节码超过 16 MiB。");
  return bytes;
}

export async function readCartridge(file) {
  const dot = file.name.lastIndexOf(".");
  const extension = dot === -1 ? "" : file.name.slice(dot + 1).toLowerCase();
  const limit = fileLimits.get(extension);
  if (!limit) throw new Error("请选择 .qian、.qbc 或 .qcart 文件。");
  if (file.size > limit) throw new Error(`.${extension} 文件超过大小上限。`);
  const bytes = new Uint8Array(await file.arrayBuffer());
  if (extension !== "qcart") {
    const title = normalizeTitle(file.name.slice(0, dot));
    return { title, type: extension === "qian" ? "source" : "bytecode", bytes };
  }

  let manifest;
  try {
    manifest = JSON.parse(decoder.decode(bytes));
  } catch {
    throw new Error("卡带必须使用 UTF-8 JSON。");
  }
  if (manifest?.format !== "qian-cart") throw new Error("无法识别卡带格式。");
  if (manifest.version !== 1) throw new Error("此播放器支持版本 1 的卡带。");
  if (typeof manifest.title !== "string" || !manifest.title.trim() || Array.from(manifest.title).length > 80) {
    throw new Error("卡带标题须包含 1 到 80 个字符。");
  }
  const { title } = manifest;
  const hasSource = Object.hasOwn(manifest, "source");
  const hasBytecode = Object.hasOwn(manifest, "bytecode");
  if (hasSource === hasBytecode) throw new Error("卡带必须包含源码或字节码中的一项。");
  if (hasBytecode) return { title, type: "bytecode", bytes: decodeBytecode(manifest.bytecode) };
  if (typeof manifest.source !== "string") throw new Error("卡带源码必须使用文本。");
  const source = encoder.encode(manifest.source);
  if (source.length > sourceLimit) throw new Error("卡带源码超过 64 KiB。");
  return { title, type: "source", bytes: source };
}

export function encodeCartridge({ title, type, bytes }) {
  const manifest = { format: "qian-cart", version: 1, title };
  if (type === "source") {
    manifest.source = decoder.decode(bytes);
  } else {
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 8192) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
    }
    manifest.bytecode = btoa(binary);
  }
  return JSON.stringify(manifest);
}
