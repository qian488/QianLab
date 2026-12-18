const palette = [
  [0, 0, 0], [0, 0, 170], [0, 170, 0], [0, 170, 170],
  [170, 0, 0], [170, 0, 170], [170, 85, 0], [170, 170, 170],
  [85, 85, 85], [85, 85, 255], [85, 255, 85], [85, 255, 255],
  [255, 85, 85], [255, 85, 255], [255, 255, 85], [255, 255, 255],
];

let audioContext;

export function playConsoleTone(freq, durationMs) {
  if (!Number.isFinite(freq) || freq <= 0 || !Number.isFinite(durationMs) || durationMs <= 0) return;
  const AudioCtx = globalThis.AudioContext ?? globalThis.webkitAudioContext;
  if (!AudioCtx) return;
  try {
    audioContext ??= new AudioCtx();
    if (audioContext.state === "suspended") void audioContext.resume().catch(() => {});
    const now = audioContext.currentTime;
    const osc = audioContext.createOscillator();
    const gain = audioContext.createGain();
    osc.type = "square";
    osc.frequency.setValueAtTime(freq, now);
    gain.gain.setValueAtTime(0.06, now);
    gain.gain.exponentialRampToValueAtTime(0.001, now + durationMs / 1000);
    osc.connect(gain);
    gain.connect(audioContext.destination);
    osc.start(now);
    osc.stop(now + durationMs / 1000);
  } catch {
    // Ignore audio unavailability in headless or restricted environments.
  }
}

export function createConsoleDisplay(canvas) {
  const width = canvas.width;
  const height = canvas.height;
  const context = canvas.getContext("2d", { alpha: false });
  const image = context.createImageData(width, height);
  const pixels = new Uint8Array(width * height);
  const committed = new Uint8Array(pixels.length);
  let dirty = true;
  let previewing = false;
  let pendingDraws = 0;
  let drawCalls = 0;

  function paint(indices) {
    for (let index = 0; index < indices.length; index += 1) {
      const offset = index * 4;
      image.data.set(palette[indices[index]], offset);
      image.data[offset + 3] = 255;
    }
    context.putImageData(image, 0, 0);
  }

  function present() {
    if (dirty) {
      committed.set(pixels);
      if (!previewing) paint(committed);
      dirty = false;
    }
    drawCalls = pendingDraws;
    pendingDraws = 0;
  }

  return {
    snapshot() {
      return committed.slice();
    },
    preview(indices) {
      previewing = Boolean(indices);
      paint(indices ?? committed);
    },
    update(indices) {
      if (indices.length !== pixels.length) throw new Error("游戏画面尺寸无效。");
      pixels.set(indices);
      dirty = true;
      present();
    },
    applyEvent(event) {
      const [first, second, third] = Array.isArray(event.args) ? event.args : [];
      switch (event.type) {
        case "render.screen":
          if (Number.isInteger(first) && first >= 0 && first < palette.length) {
            pixels.fill(first);
            pendingDraws += 1;
            dirty = true;
          }
          break;
        case "render.pixel":
          if (Number.isInteger(first) && first >= 0 && first < width &&
              Number.isInteger(second) && second >= 0 && second < height &&
              Number.isInteger(third) && third >= 0 && third < palette.length) {
            pixels[second * width + first] = third;
            pendingDraws += 1;
            dirty = true;
          }
          break;
        case "render.sprite":
          if (Number.isInteger(first) && Number.isInteger(second) && Array.isArray(third)) {
            for (let dy = 0; dy < third.length; dy += 1) {
              const row = third[dy];
              if (typeof row !== "string") continue;
              for (let dx = 0; dx < row.length; dx += 1) {
                const ch = row[dx];
                if (ch === "." || ch === " ") continue;
                const color = Number.parseInt(ch, 16);
                const px = first + dx;
                const py = second + dy;
                if (Number.isInteger(color) && color >= 0 && color < palette.length &&
                    px >= 0 && px < width && py >= 0 && py < height) {
                  pixels[py * width + px] = color;
                  pendingDraws += 1;
                  dirty = true;
                }
              }
            }
          }
          break;
        case "render.tone":
          if (Number.isInteger(first) && Number.isInteger(second)) {
            playConsoleTone(first, second);
          }
          break;
        case "render.present":
          present();
          break;
      }
    },
    reset() {
      previewing = false;
      pixels.fill(0);
      dirty = true;
      pendingDraws = 0;
      present();
    },
    get drawCalls() {
      return drawCalls;
    },
  };
}

const keyboardButtons = new Map([
  ["ArrowUp", 1], ["KeyW", 1],
  ["ArrowDown", 2], ["KeyS", 2],
  ["ArrowLeft", 4], ["KeyA", 4],
  ["ArrowRight", 8], ["KeyD", 8],
  ["Space", 16], ["Enter", 16],
]);

export function createConsoleControls(canvas, controls) {
  const held = new Map();
  let pressed = 0;

  function press(id, button) {
    held.set(id, button);
    pressed |= button;
  }

  function reset() {
    held.clear();
    pressed = 0;
  }

  canvas.addEventListener("keydown", (event) => {
    const button = keyboardButtons.get(event.code);
    if (!button) return;
    event.preventDefault();
    if (!event.repeat) press(event.code, button);
  });
  window.addEventListener("keyup", (event) => held.delete(event.code));
  window.addEventListener("blur", reset);

  controls.addEventListener("pointerdown", (event) => {
    const button = event.target.closest("[data-button]");
    if (!button || event.button !== 0) return;
    event.preventDefault();
    button.setPointerCapture(event.pointerId);
    canvas.focus();
    press(event.pointerId, Number(button.dataset.button));
  });
  for (const eventName of ["pointerup", "pointercancel", "lostpointercapture"]) {
    controls.addEventListener(eventName, (event) => held.delete(event.pointerId));
  }
  controls.addEventListener("click", (event) => {
    const button = event.target.closest("[data-button]");
    if (button && event.detail === 0) pressed |= Number(button.dataset.button);
  });

  return {
    sample() {
      let mask = pressed;
      for (const button of held.values()) mask |= button;
      pressed = 0;
      return mask;
    },
    reset,
  };
}
