/**
 * Tiny dependency-free WebGL renderer for Qian render events.
 *
 * The renderer consumes plain objects such as:
 * { type: "render.cube", id: 1, position: [0, 0, 0], rotation: [0, .4, 0],
 *   color: [.2, .7, 1, 1], size: 2 }
 */

const vertexShaderSource = `#version 100
attribute vec3 a_position;
attribute vec4 a_color;
uniform mat4 u_model;
uniform mat4 u_view;
uniform mat4 u_projection;
varying vec4 v_color;
void main() {
  gl_Position = u_projection * u_view * u_model * vec4(a_position, 1.0);
  v_color = a_color;
}`;

const fragmentShaderSource = `#version 100
precision mediump float;
varying vec4 v_color;
void main() {
  gl_FragColor = v_color;
}`;

const faceDirections = [
  [1, 1, 1],
  [1, 0.85, 0.75],
  [0.75, 0.9, 1],
  [0.65, 0.75, 0.9],
  [0.9, 0.7, 1],
  [0.75, 1, 0.75],
];

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function vec3(value, fallback = [0, 0, 0]) {
  return Array.isArray(value) && value.length >= 3
    ? [Number(value[0]) || 0, Number(value[1]) || 0, Number(value[2]) || 0]
    : fallback.slice();
}

function color4(value) {
  const source = Array.isArray(value) ? value : [0.25, 0.72, 1, 1];
  return [
    clamp(Number(source[0]) || 0, 0, 1),
    clamp(Number(source[1]) || 0, 0, 1),
    clamp(Number(source[2]) || 0, 0, 1),
    clamp(source.length > 3 ? Number(source[3]) || 0 : 1, 0, 1),
  ];
}

function identity() {
  return new Float32Array([
    1, 0, 0, 0,
    0, 1, 0, 0,
    0, 0, 1, 0,
    0, 0, 0, 1,
  ]);
}

function multiply(a, b) {
  const result = new Float32Array(16);
  for (let column = 0; column < 4; column += 1) {
    for (let row = 0; row < 4; row += 1) {
      result[column * 4 + row] =
        a[row] * b[column * 4] +
        a[4 + row] * b[column * 4 + 1] +
        a[8 + row] * b[column * 4 + 2] +
        a[12 + row] * b[column * 4 + 3];
    }
  }
  return result;
}

function translation(x, y, z) {
  const result = identity();
  result[12] = x;
  result[13] = y;
  result[14] = z;
  return result;
}

function scale(x, y, z) {
  const result = identity();
  result[0] = x;
  result[5] = y;
  result[10] = z;
  return result;
}

function rotationX(angle) {
  const result = identity();
  const cosine = Math.cos(angle);
  const sine = Math.sin(angle);
  result[5] = cosine;
  result[6] = sine;
  result[9] = -sine;
  result[10] = cosine;
  return result;
}

function rotationY(angle) {
  const result = identity();
  const cosine = Math.cos(angle);
  const sine = Math.sin(angle);
  result[0] = cosine;
  result[2] = -sine;
  result[8] = sine;
  result[10] = cosine;
  return result;
}

function rotationZ(angle) {
  const result = identity();
  const cosine = Math.cos(angle);
  const sine = Math.sin(angle);
  result[0] = cosine;
  result[1] = sine;
  result[4] = -sine;
  result[5] = cosine;
  return result;
}

function perspective(fieldOfView, aspect, near, far) {
  const factor = 1 / Math.tan(fieldOfView / 2);
  const result = new Float32Array(16);
  result[0] = factor / aspect;
  result[5] = factor;
  result[10] = (far + near) / (near - far);
  result[11] = -1;
  result[14] = (2 * far * near) / (near - far);
  return result;
}

function lookAt(eye, target, up) {
  const direction = normalize([
    eye[0] - target[0],
    eye[1] - target[1],
    eye[2] - target[2],
  ]);
  const right = normalize(cross(up, direction));
  const correctedUp = cross(direction, right);
  return new Float32Array([
    right[0], correctedUp[0], direction[0], 0,
    right[1], correctedUp[1], direction[1], 0,
    right[2], correctedUp[2], direction[2], 0,
    -dot(right, eye), -dot(correctedUp, eye), -dot(direction, eye), 1,
  ]);
}

function cross(a, b) {
  return [
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ];
}

function dot(a, b) {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}

function normalize(value) {
  const length = Math.hypot(value[0], value[1], value[2]) || 1;
  return [value[0] / length, value[1] / length, value[2] / length];
}

function compileShader(gl, type, source) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const log = gl.getShaderInfoLog(shader) || "unknown shader error";
    gl.deleteShader(shader);
    throw new Error(log);
  }
  return shader;
}

function createProgram(gl) {
  const vertexShader = compileShader(gl, gl.VERTEX_SHADER, vertexShaderSource);
  const fragmentShader = compileShader(gl, gl.FRAGMENT_SHADER, fragmentShaderSource);
  const program = gl.createProgram();
  gl.attachShader(program, vertexShader);
  gl.attachShader(program, fragmentShader);
  gl.linkProgram(program);
  gl.deleteShader(vertexShader);
  gl.deleteShader(fragmentShader);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(program) || "unknown program link error";
    gl.deleteProgram(program);
    throw new Error(log);
  }
  return program;
}

function createCubeGeometry(gl) {
  const positions = [
    [-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1],
    [1, -1, -1], [-1, -1, -1], [-1, 1, -1], [1, 1, -1],
    [-1, 1, 1], [1, 1, 1], [1, 1, -1], [-1, 1, -1],
    [-1, -1, -1], [1, -1, -1], [1, -1, 1], [-1, -1, 1],
    [1, -1, 1], [1, -1, -1], [1, 1, -1], [1, 1, 1],
    [-1, -1, -1], [-1, -1, 1], [-1, 1, 1], [-1, 1, -1],
  ];
  const faces = [
    [0, 1, 2, 0, 2, 3],
    [4, 5, 6, 4, 6, 7],
    [8, 9, 10, 8, 10, 11],
    [12, 13, 14, 12, 14, 15],
    [16, 17, 18, 16, 18, 19],
    [20, 21, 22, 20, 22, 23],
  ];
  const flattenedPositions = [];
  faces.forEach((face) => face.forEach((index) => flattenedPositions.push(...positions[index])));

  const positionBuffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, positionBuffer);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(flattenedPositions), gl.STATIC_DRAW);
  return { positionBuffer, vertexCount: flattenedPositions.length / 3 };
}

function cubeColors(baseColor) {
  const result = [];
  faceDirections.forEach((direction) => {
    for (let i = 0; i < 6; i += 1) {
      result.push(
        baseColor[0] * direction[0],
        baseColor[1] * direction[1],
        baseColor[2] * direction[2],
        baseColor[3],
      );
    }
  });
  return new Float32Array(result);
}

/**
 * Convert the compact `args` representation emitted by `qian run --json`
 * into the field representation consumed by the renderer.
 *
 * The input object is never mutated. Events that already use named fields
 * are returned unchanged, which keeps this adapter compatible with recorded
 * playground events.
 */
export function normalizeRenderEvent(event) {
  if (!event || typeof event.type !== "string") return event;
  const args = Array.isArray(event.args) ? event.args : [];
  if (!args.length) return event;

  if ((event.type === "render.clear" || event.type === "clear") && !event.color) {
    return { ...event, color: args.slice(0, 4) };
  }
  if (event.type === "render.cube" || event.type === "cube") {
    return { ...event, position: args.slice(0, 3), size: args[3] };
  }
  if (event.type === "render.rotate" || event.type === "rotate") {
    return { ...event, id: args[0] ?? event.id, rotation: args.slice(1, 4) };
  }
  if (event.type === "render.move" || event.type === "move") {
    return { ...event, id: args[0] ?? event.id, position: args.slice(1, 4) };
  }
  if (event.type === "render.color" || event.type === "color") {
    return { ...event, id: args[0] ?? event.id, color: args.slice(1, 5) };
  }
  return event;
}

export function createRenderer(canvas) {
  const gl = canvas.getContext("webgl", { antialias: true, alpha: false });
  if (!gl) {
    throw new Error("WebGL 不可用，请使用支持 WebGL 的 Chrome、Edge 或 Firefox。");
  }

  const program = createProgram(gl);
  const geometry = createCubeGeometry(gl);
  const positionLocation = gl.getAttribLocation(program, "a_position");
  const colorLocation = gl.getAttribLocation(program, "a_color");
  const modelLocation = gl.getUniformLocation(program, "u_model");
  const viewLocation = gl.getUniformLocation(program, "u_view");
  const projectionLocation = gl.getUniformLocation(program, "u_projection");
  const colorBuffer = gl.createBuffer();
  const cubes = new Map();
  let nextId = 1;
  let clearColor = [0.025, 0.035, 0.07, 1];
  let lastDrawCount = 0;

  gl.enable(gl.DEPTH_TEST);
  gl.depthFunc(gl.LEQUAL);
  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, geometry.positionBuffer);
  gl.enableVertexAttribArray(positionLocation);
  gl.vertexAttribPointer(positionLocation, 3, gl.FLOAT, false, 0, 0);

  function resize() {
    const pixelRatio = Math.min(window.devicePixelRatio || 1, 2);
    const width = Math.max(1, Math.floor(canvas.clientWidth * pixelRatio));
    const height = Math.max(1, Math.floor(canvas.clientHeight * pixelRatio));
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    gl.viewport(0, 0, canvas.width, canvas.height);
  }

  function applyEvent(event) {
    if (!event || typeof event.type !== "string") return;
    event = normalizeRenderEvent(event);
    if (event.type === "render.clear" || event.type === "clear") {
      const flatColor = event.r !== undefined || event.g !== undefined || event.b !== undefined || event.a !== undefined
        ? [event.r, event.g, event.b, event.a]
        : undefined;
      clearColor = color4(event.color || flatColor);
      return;
    }
    if (event.type === "render.cube" || event.type === "cube") {
      while (cubes.has(String(nextId))) nextId += 1;
      const id = String(event.id ?? nextId);
      const existing = cubes.get(id);
      cubes.set(id, {
        id,
        position: vec3(event.position || [event.x, event.y, event.z], existing?.position || [0, 0, 0]),
        rotation: vec3(event.rotation, existing?.rotation || [0, 0, 0]),
        color: color4(event.color || existing?.color),
        size: Number(event.size) > 0 ? Number(event.size) : existing?.size || 2,
        spin: vec3(event.spin, existing?.spin || [0, 0.65, 0]),
      });
      return;
    }
    if (event.type === "render.move" || event.type === "move") {
      const cube = cubes.get(String(event.id));
      if (cube) cube.position = vec3(event.position || [event.x, event.y, event.z], cube.position);
      return;
    }
    if (event.type === "render.rotate" || event.type === "rotate") {
      const cube = cubes.get(String(event.id));
      if (cube) cube.rotation = vec3(event.rotation || [event.x, event.y, event.z], cube.rotation);
      return;
    }
    if (event.type === "render.color" || event.type === "color") {
      const cube = cubes.get(String(event.id));
      if (cube) cube.color = color4(event.color || [event.r, event.g, event.b, event.a]);
    }
  }

  function reset() {
    cubes.clear();
    nextId = 1;
    clearColor = [0.025, 0.035, 0.07, 1];
    lastDrawCount = 0;
  }

  function captureScene() {
    if (cubes.size > 256) return null;
    // Transform updates replace arrays, so a shallow copy of each cube preserves the frame.
    return { color: clearColor, cubes: Array.from(cubes.values(), (cube) => ({ ...cube })) };
  }

  function renderScene(scene, timeMs = 0, animate = false) {
    resize();
    gl.clearColor(...scene.color);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.useProgram(program);
    const aspect = canvas.width / Math.max(1, canvas.height);
    const view = lookAt([0, 1.2, 7], [0, 0, 0], [0, 1, 0]);
    const projection = perspective(Math.PI / 3, aspect, 0.1, 100);
    gl.uniformMatrix4fv(viewLocation, false, view);
    gl.uniformMatrix4fv(projectionLocation, false, projection);
    gl.bindBuffer(gl.ARRAY_BUFFER, geometry.positionBuffer);
    gl.enableVertexAttribArray(positionLocation);
    gl.vertexAttribPointer(positionLocation, 3, gl.FLOAT, false, 0, 0);
    lastDrawCount = 0;
    scene.cubes.forEach((cube) => {
      const elapsed = animate ? timeMs * 0.001 : 0;
      const rotation = [
        cube.rotation[0] + elapsed * cube.spin[0],
        cube.rotation[1] + elapsed * cube.spin[1],
        cube.rotation[2] + elapsed * cube.spin[2],
      ];
      let model = translation(...cube.position);
      model = multiply(model, rotationX(rotation[0]));
      model = multiply(model, rotationY(rotation[1]));
      model = multiply(model, rotationZ(rotation[2]));
      model = multiply(model, scale(cube.size / 2, cube.size / 2, cube.size / 2));
      gl.uniformMatrix4fv(modelLocation, false, model);
      gl.bindBuffer(gl.ARRAY_BUFFER, colorBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, cubeColors(cube.color), gl.DYNAMIC_DRAW);
      gl.enableVertexAttribArray(colorLocation);
      gl.vertexAttribPointer(colorLocation, 4, gl.FLOAT, false, 0, 0);
      gl.drawArrays(gl.TRIANGLES, 0, geometry.vertexCount);
      lastDrawCount += 1;
    });
  }

  return {
    applyEvent,
    reset,
    captureScene,
    renderScene,
    render(timeMs, animate) {
      renderScene({ color: clearColor, cubes }, timeMs, animate);
    },
    get drawCalls() {
      return lastDrawCount;
    },
    get cubeCount() {
      return cubes.size;
    },
  };
}

