// Three ways to put decoded tiles on a canvas: 2D putImageData, createImageBitmap + drawImage,
// and WebGL2 texSubImage2D into one texture per frame (also gives pan/zoom).
import type { Tile } from "./decode";

export type PaintMode = "put" | "bitmap" | "gl";

export interface FrameSurface { frame: number; w: number; h: number; cssW: number; cssH: number }

export class Painter {
  mode: PaintMode = "gl";
  /** Wait for the GPU after each paint (measurement build): gl.finish / a 1px readback. */
  sync = true;
  stage: HTMLElement;
  canvases = new Map<number, { c: HTMLCanvasElement; ctx: CanvasRenderingContext2D; s: FrameSurface }>();
  // WebGL state
  gl?: WebGL2RenderingContext;
  glCanvas?: HTMLCanvasElement;
  prog?: WebGLProgram;
  tex = new Map<number, { t: WebGLTexture; s: FrameSurface; ox: number; oy: number }>();
  view = { x: 0, y: 0, zoom: 1 };
  uView?: WebGLUniformLocation | null;
  uRect?: WebGLUniformLocation | null;
  renderer = "";

  constructor(stage: HTMLElement) { this.stage = stage; }

  setMode(m: PaintMode) {
    this.mode = m;
    this.stage.replaceChildren();
    this.canvases.clear();
    this.tex.clear();
    this.gl = undefined;
  }

  addFrame(s: FrameSurface) {
    if (this.mode === "gl") this.addGlFrame(s);
    else {
      const c = document.createElement("canvas");
      c.width = s.w; c.height = s.h;
      c.style.cssText = `width:${s.cssW}px;height:${s.cssH}px;display:inline-block;margin-right:8px`;
      this.stage.appendChild(c);
      const ctx = c.getContext("2d", { alpha: false, desynchronized: false })!;
      this.canvases.set(s.frame, { c, ctx, s });
    }
  }

  removeFrame(frame: number) {
    this.canvases.get(frame)?.c.remove();
    this.canvases.delete(frame);
    const t = this.tex.get(frame);
    if (t && this.gl) this.gl.deleteTexture(t.t);
    this.tex.delete(frame);
    if (this.mode === "gl") this.layout();
  }

  private initGl() {
    const c = document.createElement("canvas");
    // One canvas for the whole 3-frame board, sized in CSS px; backing store at the device ratio.
    const dpr = window.devicePixelRatio || 1;
    c.width = Math.round(1800 * dpr); c.height = Math.round(1000 * dpr);
    c.style.cssText = "width:1800px;height:1000px";
    this.stage.appendChild(c);
    const gl = c.getContext("webgl2", { alpha: false, antialias: false, preserveDrawingBuffer: false, powerPreference: "high-performance" })!;
    const dbg = gl.getExtension("WEBGL_debug_renderer_info");
    this.renderer = dbg ? String(gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL)) : String(gl.getParameter(gl.RENDERER));
    const vs = `#version 300 es
in vec2 p; uniform vec4 uRect; uniform vec3 uView; out vec2 uv;
void main(){ uv=p; vec2 world=uRect.xy+p*uRect.zw; vec2 px=(world*uView.z+uView.xy); gl_Position=vec4(px.x/${c.width / dpr}.0*2.0-1.0, 1.0-px.y/${c.height / dpr}.0*2.0, 0, 1);} `;
    const fs = `#version 300 es
precision mediump float; uniform sampler2D t; in vec2 uv; out vec4 o; void main(){ o=texture(t,uv);} `;
    const sh = (type: number, src: string) => { const s = gl.createShader(type)!; gl.shaderSource(s, src); gl.compileShader(s); if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s) ?? "shader"); return s; };
    const prog = gl.createProgram()!;
    gl.attachShader(prog, sh(gl.VERTEX_SHADER, vs)); gl.attachShader(prog, sh(gl.FRAGMENT_SHADER, fs));
    gl.linkProgram(prog);
    gl.useProgram(prog);
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(prog, "p");
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);
    this.gl = gl; this.glCanvas = c; this.prog = prog;
    this.uView = gl.getUniformLocation(prog, "uView");
    this.uRect = gl.getUniformLocation(prog, "uRect");
  }

  private addGlFrame(s: FrameSurface) {
    if (!this.gl) this.initGl();
    const gl = this.gl!;
    const t = gl.createTexture()!;
    gl.bindTexture(gl.TEXTURE_2D, t);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, s.w, s.h);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this.tex.set(s.frame, { t, s, ox: 0, oy: 0 });
    this.layout();
  }

  /** Frames side by side in CSS px (world units), 24 px apart. */
  layout() {
    let x = 16;
    for (const f of this.tex.values()) { f.ox = x; f.oy = 16; x += f.s.cssW + 24; }
  }

  /** Paints tiles of `frame`. Returns when the GPU/canvas has the pixels (when `sync`). */
  paint(frame: number, tiles: Tile[]) {
    if (this.mode === "gl") return this.paintGl(frame, tiles);
    const c = this.canvases.get(frame);
    if (!c) return;
    for (const t of tiles) {
      if (t.bmp) c.ctx.drawImage(t.bmp, t.x, t.y);
      else if (this.mode === "put") c.ctx.putImageData(new ImageData(t.data as Uint8ClampedArray<ArrayBuffer>, t.w, t.h), t.x, t.y);
      else {
        // createImageBitmap is async: collect, the caller awaits `pending`.
        this.pending.push(createImageBitmap(new ImageData(t.data as Uint8ClampedArray<ArrayBuffer>, t.w, t.h)).then((b) => { c.ctx.drawImage(b, t.x, t.y); b.close(); }));
      }
    }
  }
  pending: Promise<void>[] = [];

  async settle() {
    if (this.pending.length) { await Promise.all(this.pending); this.pending = []; }
    if (this.sync) {
      if (this.mode === "gl") this.gl!.finish();
      else for (const c of this.canvases.values()) c.ctx.getImageData(0, 0, 1, 1); // forces the canvas to flush
    }
  }

  private paintGl(frame: number, tiles: Tile[]) {
    const gl = this.gl!;
    const f = this.tex.get(frame);
    if (!f) return;
    gl.bindTexture(gl.TEXTURE_2D, f.t);
    for (const t of tiles) {
      if (t.bmp) gl.texSubImage2D(gl.TEXTURE_2D, 0, t.x, t.y, gl.RGBA, gl.UNSIGNED_BYTE, t.bmp);
      else gl.texSubImage2D(gl.TEXTURE_2D, 0, t.x, t.y, t.w, t.h, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(t.data!.buffer, t.data!.byteOffset, t.data!.byteLength));
    }
    this.drawGl();
  }

  drawGl() {
    const gl = this.gl;
    if (!gl) return;
    gl.viewport(0, 0, gl.drawingBufferWidth, gl.drawingBufferHeight);
    gl.clearColor(0.13, 0.13, 0.13, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform3f(this.uView!, this.view.x, this.view.y, this.view.zoom);
    for (const f of this.tex.values()) {
      gl.bindTexture(gl.TEXTURE_2D, f.t);
      gl.uniform4f(this.uRect!, f.ox, f.oy, f.s.cssW, f.s.cssH);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }
  }
}
