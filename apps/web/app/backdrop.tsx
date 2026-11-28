import { useEffect, useRef } from "react";

/**
 * The neon grid behind the page: an endless floor scrolling toward you under a thin horizon line,
 * in the accent colour, drawn by a fragment shader on a canvas that fills the page's grid area.
 *
 * Not CSS 3D: the browser samples a tilted layer without mipmaps, so distant 1px lines alias and
 * flicker as they move. Here each pixel finds its own point on the floor and how much of it the
 * lines cover, from the screen-space derivatives of the floor coordinates: a line thinner than a
 * pixel dims to its coverage instead of popping in and out, and where cells shrink under two
 * pixels the lines even out into a flat glow, which fades out before the horizon. Plain WebGL 1,
 * with nothing to install.
 */
export function Backdrop() {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    if (canvas.current === null) return;
    return drawGrid(canvas.current);
  }, []);
  return (
    <div className="backdrop" aria-hidden="true">
      <canvas ref={canvas} />
    </div>
  );
}

/** Seconds the floor takes to scroll one cell toward you. */
const CELL_SECONDS = 1.6;

const VERTEX = `attribute vec2 a_position;
void main() { gl_Position = vec4(a_position, 0.0, 1.0); }
`;

const FRAGMENT = `#extension GL_OES_standard_derivatives : enable
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

uniform vec2 u_size;    // the canvas, in its own pixels
uniform float u_scale;  // canvas pixels per CSS pixel
uniform float u_phase;  // how far the floor has scrolled toward you, in cells, 0 to 1
uniform vec3 u_accent;

// The horizon, from the top, as a share of the height.
const float HORIZON = 0.38;
// A cell's side in eye heights above the floor, and a line's width as a share of a cell.
const float CELL = 0.14;
const float LINE = 0.02;
const float LINE_ALPHA = 0.42;
const float HORIZON_ALPHA = 0.5;

// How much of this pixel the lines cover, 0 to 1, at floor point uv (in cells). A line is drawn at
// least a pixel wide but dimmed to the share of the pixel it really covers, and once cells are
// under two pixels it fades to its average cover, so far lines even out instead of shimmering.
float grid(vec2 uv) {
  vec2 dx = dFdx(uv);
  vec2 dy = dFdy(uv);
  vec2 pixel = max(vec2(length(vec2(dx.x, dy.x)), length(vec2(dx.y, dy.y))), vec2(1e-6));
  vec2 drawn = max(vec2(LINE), pixel);
  vec2 dist = abs(fract(uv + 0.5) - 0.5);
  vec2 cover = 1.0 - smoothstep(drawn * 0.5 - pixel * 0.75, drawn * 0.5 + pixel * 0.75, dist);
  cover *= LINE / drawn;
  cover = mix(cover, vec2(LINE), clamp(pixel * 2.0 - 1.0, 0.0, 1.0));
  return mix(cover.x, 1.0, cover.y);
}

// Interleaved gradient noise, 0 to 1: a dither of under one 8-bit step, so the faint fade has no bands.
float noise(vec2 p) {
  return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
}

void main() {
  // From the middle of the horizon, in canvas heights; y is negative below it.
  vec2 p = (gl_FragCoord.xy - vec2(0.5 * u_size.x, (1.0 - HORIZON) * u_size.y)) / u_size.y;
  // Looking down at the floor through a pixel this far below the horizon, the floor point is
  // 1 / below eye heights ahead. Computed for every pixel: derivatives are undefined in a branch.
  float below = max(-p.y, 1e-4);
  vec2 uv = vec2(p.x, 1.0) / (below * CELL) + vec2(0.0, u_phase);
  float ground = grid(uv) * smoothstep(0.0, 0.3, -p.y) * LINE_ALPHA;

  float fromHorizon = abs(p.y) * u_size.y / u_scale;           // in CSS pixels
  float across = abs(gl_FragCoord.x / u_size.x - 0.5) * 2.0;   // 0 in the middle, 1 at the sides
  float horizon = (1.0 - smoothstep(0.0, 1.0, fromHorizon)) * (1.0 - smoothstep(0.2, 1.0, across)) * HORIZON_ALPHA;

  float alpha = min(ground + horizon, 1.0);
  alpha = clamp(alpha + (noise(gl_FragCoord.xy) - 0.5) / 255.0 * step(1.0 / 255.0, alpha), 0.0, 1.0);
  gl_FragColor = vec4(u_accent * alpha, alpha);
}
`;

interface Scene {
  size: WebGLUniformLocation;
  scale: WebGLUniformLocation;
  phase: WebGLUniformLocation;
  accent: WebGLUniformLocation;
}

/**
 * Draws the grid on `canvas` until the returned function stops it: every frame, or under reduced
 * motion once, again on each resize or accent change. Without WebGL the page keeps its plain
 * background; a shader the driver rejects is logged.
 */
function drawGrid(canvas: HTMLCanvasElement): () => void {
  const gl = canvas.getContext("webgl", {
    antialias: false,
    depth: false,
    stencil: false,
    powerPreference: "low-power",
  });
  if (gl === null) return () => {};
  let scene = setup(gl);
  let accent = readAccent();
  /** Canvas pixels per CSS pixel. */
  let scale = window.devicePixelRatio;
  const still = window.matchMedia("(prefers-reduced-motion: reduce)");

  const draw = (now: number) => {
    if (scene === null) return;
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.uniform2f(scene.size, canvas.width, canvas.height);
    gl.uniform1f(scene.scale, scale);
    gl.uniform1f(scene.phase, still.matches ? 0 : (now / 1000 / CELL_SECONDS) % 1);
    gl.uniform3fv(scene.accent, accent);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  };

  let frame = 0;
  const loop = (now: number) => {
    draw(now);
    frame = requestAnimationFrame(loop);
  };
  const start = () => {
    cancelAnimationFrame(frame);
    if (still.matches) draw(0);
    else frame = requestAnimationFrame(loop);
  };

  // Resizing clears the canvas, and these callbacks run after this frame's animation callback,
  // so draw straight away rather than show an empty frame while a sidebar is dragged.
  const exact = "devicePixelContentBoxSize" in ResizeObserverEntry.prototype;
  const resize = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const box = exact ? entry.devicePixelContentBoxSize[0] : undefined;
      canvas.width = box?.inlineSize ?? Math.round(entry.contentRect.width * window.devicePixelRatio);
      canvas.height = box?.blockSize ?? Math.round(entry.contentRect.height * window.devicePixelRatio);
      if (entry.contentRect.width > 0) scale = canvas.width / entry.contentRect.width;
    }
    draw(performance.now());
  });
  resize.observe(canvas, exact ? { box: "device-pixel-content-box" } : {});

  // prefs.ts sets the theme's tokens on <html>'s style, including on a system light/dark switch.
  const theme = new MutationObserver(() => {
    accent = readAccent();
    draw(performance.now());
  });
  theme.observe(document.documentElement, { attributes: true, attributeFilter: ["style"] });

  // The GPU can drop the context (a driver update, a reset); the canvas stays blank until it's back.
  const lost = (event: Event) => {
    event.preventDefault();
    scene = null;
  };
  const restored = () => {
    scene = setup(gl);
    draw(performance.now());
  };
  canvas.addEventListener("webglcontextlost", lost);
  canvas.addEventListener("webglcontextrestored", restored);
  still.addEventListener("change", start);
  start();

  return () => {
    cancelAnimationFrame(frame);
    resize.disconnect();
    theme.disconnect();
    canvas.removeEventListener("webglcontextlost", lost);
    canvas.removeEventListener("webglcontextrestored", restored);
    still.removeEventListener("change", start);
  };
}

/** The program, with one triangle that covers the canvas; null, logged, if the driver refuses it. */
function setup(gl: WebGLRenderingContext): Scene | null {
  if (gl.getExtension("OES_standard_derivatives") === null) return failed("no OES_standard_derivatives");
  const program = gl.createProgram();
  if (program === null) return null; // The context is lost; "webglcontextrestored" sets up again.
  for (const [type, source] of [
    [gl.VERTEX_SHADER, VERTEX],
    [gl.FRAGMENT_SHADER, FRAGMENT],
  ] as const) {
    const shader = gl.createShader(type);
    if (shader === null) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) return failed(gl.getShaderInfoLog(shader));
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return failed(gl.getProgramInfoLog(program));
  // biome-ignore lint/correctness/useHookAtTopLevel: WebGL's useProgram, not a React hook
  gl.useProgram(program);

  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const position = gl.getAttribLocation(program, "a_position");
  gl.enableVertexAttribArray(position);
  gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);

  const size = gl.getUniformLocation(program, "u_size");
  const scale = gl.getUniformLocation(program, "u_scale");
  const phase = gl.getUniformLocation(program, "u_phase");
  const accent = gl.getUniformLocation(program, "u_accent");
  if (size === null || scale === null || phase === null || accent === null) return failed("a uniform is missing");
  return { size, scale, phase, accent };
}

function failed(reason: string | null): null {
  console.error(`The backdrop grid can't draw: ${reason ?? "unknown reason"}`);
  return null;
}

/** The accent prefs.ts put on <html>, as 0-to-1 channels. themes.ts keeps every colour as #rrggbb. */
function readAccent(): [number, number, number] {
  const value = document.documentElement.style.getPropertyValue("--accent");
  if (!/^#[0-9a-f]{6}$/i.test(value)) throw new Error(`--accent is "${value}", not #rrggbb`);
  const n = Number.parseInt(value.slice(1), 16);
  return [(n >> 16) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
}
