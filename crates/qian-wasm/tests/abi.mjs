import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const artifact = new URL("../../../target/wasm32-unknown-unknown/release/qian_wasm.wasm", import.meta.url);
const module = await WebAssembly.compile(await readFile(artifact));
const encoder = new TextEncoder();
const decoder = new TextDecoder();

async function createHost() {
  const { exports: api } = await WebAssembly.instantiate(module);
  const read = (pointer, length) => new Uint8Array(api.memory.buffer, pointer, length);
  const result = () => JSON.parse(decoder.decode(read(api.qian_result_ptr(), api.qian_result_len())));
  function load(input, operation) {
    const bytes = typeof input === "string" ? encoder.encode(input) : input;
    const pointer = api.qian_input_reserve(bytes.length);
    assert.notEqual(pointer, 0);
    read(pointer, bytes.length).set(bytes);
    operation();
    return result();
  }
  return {
    loadSource: (source) => load(source, api.qian_load_source),
    loadBytecode: (bytes) => load(bytes, api.qian_load_bytecode),
    compile: (source) => load(source, api.qian_compile_source),
    framebuffer: () => read(api.qian_pixels_ptr(), 640).slice(),
    bytecode: () => read(api.qian_bytecode_ptr(), api.qian_bytecode_len()).slice(),
    frame(mask) {
      api.qian_frame(mask);
      return result();
    },
  };
}

test("runs source and bytes using the exported Wasm buffers", async () => {
  assert.deepEqual(WebAssembly.Module.imports(module), []);
  const host = await createHost();
  const source = `
    print("hello", buttons(), frame());
    screen(1);
    pixel(31, 19, buttons());
    present();
    pixel(0, 0, 5);
    print(frame());
  `;

  assert.deepEqual(host.loadSource(source), { status: "ready", frame: 0, output: [] });
  assert.deepEqual(host.frame(8), { status: "presented", frame: 1, output: ["hello 8 0"] });
  const presented = host.framebuffer();
  assert.equal(presented[0], 1);
  assert.equal(presented[639], 8);

  assert.deepEqual(host.compile(source), { status: "compiled", frame: 1, output: [] });
  const bytes = host.bytecode();
  assert.equal(decoder.decode(bytes.subarray(0, 4)), "QBC0");
  assert.deepEqual(host.frame(0), { status: "finished", frame: 1, output: ["1"] });
  assert.deepEqual(host.framebuffer(), presented);

  assert.deepEqual(host.loadBytecode(bytes), { status: "ready", frame: 0, output: [] });
  assert.deepEqual(host.frame(8), { status: "presented", frame: 1, output: ["hello 8 0"] });
  assert.deepEqual(host.framebuffer(), presented);
});

test("returns structured load, runtime and instruction budget diagnostics", async () => {
  const host = await createHost();
  assert.equal(host.loadSource(Uint8Array.of(0xff)).kind, "input");
  assert.equal(host.loadBytecode(Uint8Array.of()).kind, "bytecode");
  const invalid = host.loadSource("let x = 1;\nprint(missing);");
  assert.equal(invalid.kind, "compile");
  assert.equal(invalid.line, 2);
  assert.equal(invalid.column, 7);

  assert.equal(host.loadSource("screen(1); present(); pixel(32, 0, 1);").status, "ready");
  assert.equal(host.frame(32).kind, "input");
  assert.equal(host.frame(0).status, "presented");
  const error = host.frame(0);
  assert.equal(error.kind, "runtime");
  assert.equal(error.frame, 1);
  assert.equal(host.framebuffer()[0], 1);
  assert.deepEqual(host.frame(0), error);

  assert.equal(host.loadSource("while true {}").status, "ready");
  assert.equal(host.frame(0).kind, "budget");
});
