const decoder = new TextDecoder();
let initialization;

async function instantiate() {
  const response = await fetch(new URL("./qian_wasm.wasm", import.meta.url));
  if (!response.ok) throw new Error(`无法载入 WebAssembly（HTTP ${response.status}）。`);
  const { instance } = await WebAssembly.instantiate(await response.arrayBuffer());
  return instance.exports;
}

function readResult(runtime) {
  const bytes = new Uint8Array(runtime.memory.buffer, runtime.qian_result_ptr(), runtime.qian_result_len());
  return JSON.parse(decoder.decode(bytes));
}

self.addEventListener("message", async ({ data: { id, operation, argument } }) => {
  try {
    initialization ??= instantiate().catch((error) => {
      initialization = undefined;
      throw error;
    });
    const runtime = await initialization;
    if (operation === "frame") {
      runtime.qian_frame(argument);
    } else {
      const location = runtime.qian_input_reserve(argument.length);
      if (!location) {
        self.postMessage({ id, result: readResult(runtime) });
        return;
      }
      new Uint8Array(runtime.memory.buffer, location, argument.length).set(argument);
      if (operation === "source") {
        runtime.qian_load_source();
      } else if (operation === "bytecode") {
        runtime.qian_load_bytecode();
      } else {
        throw new Error("无法识别游戏操作。");
      }
    }
    const result = readResult(runtime);
    if (result.status === "presented") {
      result.pixels = new Uint8Array(runtime.memory.buffer, runtime.qian_pixels_ptr(), 32 * 20).slice();
      self.postMessage({ id, result }, [result.pixels.buffer]);
    } else {
      self.postMessage({ id, result });
    }
  } catch (error) {
    self.postMessage({ id, error: error.message });
  }
});
