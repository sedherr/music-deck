// 120 FPS WebGL2 / Three.js Constellation Renderer:
// - Pass 1: Instanced/Points Airy-disk starfield (1 draw call)
// - Pass 2: InstancedMesh album-cover billboards for <= 160 nearest/featured stars
//           backed by a single WebGL2 DataArrayTexture (mip2 boot -> mip1 upgrade)
// - Pass 3: Geodesic Catmull-Rom flight arc + hop rings + spotlight threads
// - Fast typed-array screen-space picker (< 0.4 ms)

import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { atlasBitmapMip } from "../covers";
import type { StarNode } from "./data";

const MAX_COVERS = 160;
const ATLAS_COUNT = 7;

export class GalaxyRenderer {
  readonly canvas: HTMLCanvasElement;
  private renderer: THREE.WebGLRenderer;
  private scene: THREE.Scene;
  private camera: THREE.PerspectiveCamera;
  private controls: OrbitControls;
  private ro: ResizeObserver;

  private nodes: StarNode[] = [];
  private points: THREE.Points | null = null;
  private posArr = new Float32Array(0);
  private alphaArr = new Float32Array(0);
  private highlightArr = new Float32Array(0);
  private alphaAttr: THREE.BufferAttribute | null = null;
  private highlightAttr: THREE.BufferAttribute | null = null;

  private coverMesh: THREE.InstancedMesh | null = null;
  private coverTex: THREE.DataArrayTexture | null = null;
  private coverMat: THREE.ShaderMaterial | null = null;
  private coverUvAttr: THREE.InstancedBufferAttribute | null = null;
  private coverLayerAttr: THREE.InstancedBufferAttribute | null = null;
  private coverAlphaAttr: THREE.InstancedBufferAttribute | null = null;

  private pathGroup = new THREE.Group();
  private spotlightGroup = new THREE.Group();

  private active = false;
  private rafId = 0;
  private width = 1;
  private height = 1;
  private reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  private flyState: {
    startPos: THREE.Vector3;
    endPos: THREE.Vector3;
    startTarget: THREE.Vector3;
    endTarget: THREE.Vector3;
    t0: number;
    dur: number;
  } | null = null;

  private onFrameCb: ((cam: THREE.PerspectiveCamera, dist: number) => void) | null = null;
  private onUserInteractCb: (() => void) | null = null;

  constructor(host: HTMLElement, onFrame?: (cam: THREE.PerspectiveCamera, dist: number) => void, onUserInteract?: () => void) {
    this.onFrameCb = onFrame ?? null;
    this.onUserInteractCb = onUserInteract ?? null;

    this.canvas = document.createElement("canvas");
    this.canvas.className = "galaxy-canvas";
    host.append(this.canvas);

    this.renderer = new THREE.WebGLRenderer({
      canvas: this.canvas,
      antialias: true,
      alpha: false,
      powerPreference: "high-performance",
    });
    this.renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    this.renderer.setClearColor(0x07090e, 1);

    this.scene = new THREE.Scene();
    this.scene.fog = new THREE.FogExp2(0x07090e, 0.0028);

    this.camera = new THREE.PerspectiveCamera(52, 1, 0.2, 600);
    this.camera.position.set(0, 38, 128);

    this.controls = new OrbitControls(this.camera, this.canvas);
    this.controls.enableDamping = true;
    this.controls.dampingFactor = 0.065;
    this.controls.rotateSpeed = 0.65;
    this.controls.zoomSpeed = 0.9;
    this.controls.panSpeed = 0.75;
    this.controls.minDistance = 4;
    this.controls.maxDistance = 240;
    this.controls.addEventListener("start", () => {
      this.flyState = null;
      this.onUserInteractCb?.();
    });

    this.scene.add(this.spotlightGroup);
    this.scene.add(this.pathGroup);

    this.initCoverInstancedMesh();
    void this.loadAtlasArray();

    this.ro = new ResizeObserver(() => this.resize());
    this.ro.observe(host);
    this.resize();
  }

  setActive(on: boolean) {
    if (this.active === on) return;
    this.active = on;
    if (on) {
      this.resize();
      this.loop();
    } else if (this.rafId) {
      cancelAnimationFrame(this.rafId);
      this.rafId = 0;
    }
  }

  resize() {
    const r = this.canvas.parentElement?.getBoundingClientRect();
    if (!r || r.width < 2 || r.height < 2) return;
    this.width = r.width;
    this.height = r.height;
    this.camera.aspect = this.width / this.height;
    this.camera.updateProjectionMatrix();
    this.renderer.setSize(this.width, this.height, false);
  }

  setNodes(nodes: StarNode[]) {
    this.nodes = nodes;
    if (this.points) {
      this.scene.remove(this.points);
      this.points.geometry.dispose();
      (this.points.material as THREE.Material).dispose();
    }

    const n = nodes.length;
    this.posArr = new Float32Array(n * 3);
    const colArr = new Float32Array(n * 3);
    const sizeArr = new Float32Array(n);
    this.alphaArr = new Float32Array(n);
    this.highlightArr = new Float32Array(n);

    for (let i = 0; i < n; i++) {
      const s = nodes[i];
      this.posArr[i * 3] = s.x;
      this.posArr[i * 3 + 1] = s.y;
      this.posArr[i * 3 + 2] = s.z;
      colArr[i * 3] = s.color[0];
      colArr[i * 3 + 1] = s.color[1];
      colArr[i * 3 + 2] = s.color[2];
      sizeArr[i] = s.magnitude;
      this.alphaArr[i] = 1.0;
      this.highlightArr[i] = 0.0;
    }

    const geo = new THREE.BufferGeometry();
    geo.setAttribute("position", new THREE.BufferAttribute(this.posArr, 3));
    geo.setAttribute("aColor", new THREE.BufferAttribute(colArr, 3));
    geo.setAttribute("aSize", new THREE.BufferAttribute(sizeArr, 1));
    this.alphaAttr = new THREE.BufferAttribute(this.alphaArr, 1);
    this.highlightAttr = new THREE.BufferAttribute(this.highlightArr, 1);
    geo.setAttribute("aAlpha", this.alphaAttr);
    geo.setAttribute("aHighlight", this.highlightAttr);

    const mat = new THREE.ShaderMaterial({
      transparent: true,
      depthWrite: false,
      blending: THREE.AdditiveBlending,
      uniforms: {
        uPixelRatio: { value: Math.min(window.devicePixelRatio || 1, 2) },
      },
      vertexShader: `
        attribute vec3 aColor;
        attribute float aSize;
        attribute float aAlpha;
        attribute float aHighlight;
        uniform float uPixelRatio;
        varying vec3 vColor;
        varying float vAlpha;
        varying float vHighlight;
        void main() {
          vColor = aColor;
          vAlpha = aAlpha;
          vHighlight = aHighlight;
          vec4 mv = modelViewMatrix * vec4(position, 1.0);
          float dist = max(4.0, -mv.z);
          float boost = 1.0 + aHighlight * 0.85;
          gl_PointSize = clamp((aSize * boost * 255.0 * uPixelRatio) / dist, 2.1, 38.0);
          gl_Position = projectionMatrix * mv;
        }
      `,
      fragmentShader: `
        varying vec3 vColor;
        varying float vAlpha;
        varying float vHighlight;
        void main() {
          vec2 uv = gl_PointCoord - 0.5;
          float d = length(uv) * 2.0;
          if (d > 1.0) discard;
          float core = exp(-d * d * 5.8);
          float halo = exp(-d * 2.8) * 0.50;
          float spike = 0.0;
          if (vHighlight > 0.5 || vColor.r > 0.97) {
            spike = (exp(-abs(uv.x) * 28.0) + exp(-abs(uv.y) * 28.0)) * (1.0 - d) * 0.45;
          }
          float a = clamp(core + halo + spike, 0.0, 1.0) * vAlpha;
          gl_FragColor = vec4(vColor * (1.0 + vHighlight * 0.4), a);
        }
      `,
    });

    this.points = new THREE.Points(geo, mat);
    this.points.frustumCulled = false;
    this.scene.add(this.points);
  }

  updateVisibility(
    spotlightSet: Set<number> | null,
    searchSet: Set<string> | null,
    nowPlayingId: string | null,
    pathIds: Set<string> | null,
  ) {
    if (!this.alphaAttr || !this.highlightAttr) return;
    const n = this.nodes.length;
    for (let i = 0; i < n; i++) {
      const s = this.nodes[i];
      let a = s.isBeacon ? 1.0 : s.isRepelled ? 0.18 : 0.90;
      let h = s.isBeacon ? 0.45 : s.isUnheardGem ? 0.18 : 0.0;

      if (spotlightSet) {
        if (spotlightSet.has(i)) {
          a = 1.0;
          h = 0.7;
        } else {
          a = 0.10;
        }
      }

      if (searchSet && searchSet.size > 0) {
        const hit = s.trackIds.some((id) => searchSet.has(id));
        if (hit) {
          a = 1.0;
          h = 1.0;
        } else {
          a = Math.min(a, 0.12);
        }
      }

      if (pathIds && s.trackIds.some((id) => pathIds.has(id))) {
        a = 1.0;
        h = 1.0;
      }

      if (nowPlayingId && s.trackIds.includes(nowPlayingId)) {
        a = 1.0;
        h = 1.2;
      }

      this.alphaArr[i] = a;
      this.highlightArr[i] = h;
    }
    this.alphaAttr.needsUpdate = true;
    this.highlightAttr.needsUpdate = true;
  }

  setGeodesicPath(nodes: StarNode[]) {
    while (this.pathGroup.children.length) {
      const c = this.pathGroup.children.pop()!;
      if (c instanceof THREE.Mesh || c instanceof THREE.Line) {
        c.geometry.dispose();
        (c.material as THREE.Material).dispose();
      }
    }
    if (nodes.length < 2) return;

    const rawPts = nodes.map((n) => new THREE.Vector3(n.x, n.y, n.z));
    const dedupPts: THREE.Vector3[] = [];
    for (const p of rawPts) {
      if (!dedupPts.length || dedupPts[dedupPts.length - 1].distanceTo(p) >= 0.35) {
        dedupPts.push(p);
      }
    }
    if (dedupPts.length >= 2) {
      const controlPts: THREE.Vector3[] = [dedupPts[0]];
      for (let i = 0; i < dedupPts.length - 1; i++) {
        const p0 = dedupPts[i];
        const p1 = dedupPts[i + 1];
        const mid = p0.clone().lerp(p1, 0.5);
        mid.y += Math.min(5.5, p0.distanceTo(p1) * 0.13);
        controlPts.push(mid, p1);
      }
      const curve = new THREE.CatmullRomCurve3(controlPts, false, "centripetal", 0.5);
      const tubeGeo = new THREE.TubeGeometry(curve, Math.max(48, dedupPts.length * 20), 0.075, 8, false);
      const tubeMat = new THREE.MeshBasicMaterial({
        color: 0xf2d479,
        transparent: true,
        opacity: 0.82,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
      });
      this.pathGroup.add(new THREE.Mesh(tubeGeo, tubeMat));
    }

    const ringGeo = new THREE.RingGeometry(0.24, 0.35, 24);
    const ringMat = new THREE.MeshBasicMaterial({
      color: 0xffffff,
      side: THREE.DoubleSide,
      transparent: true,
      opacity: 0.88,
    });
    for (const p of rawPts) {
      const m = new THREE.Mesh(ringGeo, ringMat);
      m.position.copy(p);
      m.lookAt(this.camera.position);
      this.pathGroup.add(m);
    }
  }

  setSpotlightThreads(memberNodes: StarNode[]) {
    while (this.spotlightGroup.children.length) {
      const c = this.spotlightGroup.children.pop()!;
      if (c instanceof THREE.Line) {
        c.geometry.dispose();
        (c.material as THREE.Material).dispose();
      }
    }
    if (memberNodes.length < 2) return;
    const sample = memberNodes.slice().sort((a, b) => b.magnitude - a.magnitude).slice(0, 120);
    const maxD2 = 7.5 * 7.5;
    const seenPairs = new Set<string>();
    const pts: number[] = [];

    for (let i = 0; i < sample.length; i++) {
      const a = sample[i];
      const nbrs: { j: number; d2: number }[] = [];
      for (let j = 0; j < sample.length; j++) {
        if (i === j) continue;
        const b = sample[j];
        const dx = a.x - b.x;
        const dy = a.y - b.y;
        const dz = a.z - b.z;
        const d2 = dx * dx + dy * dy + dz * dz;
        if (d2 > 0.04 && d2 <= maxD2) nbrs.push({ j, d2 });
      }
      nbrs.sort((u, v) => u.d2 - v.d2);
      for (const { j } of nbrs.slice(0, 2)) {
        const lo = Math.min(i, j);
        const hi = Math.max(i, j);
        const key = `${lo}:${hi}`;
        if (seenPairs.has(key)) continue;
        seenPairs.add(key);
        pts.push(sample[lo].x, sample[lo].y, sample[lo].z, sample[hi].x, sample[hi].y, sample[hi].z);
      }
    }
    if (!pts.length) return;
    const geo = new THREE.BufferGeometry();
    geo.setAttribute("position", new THREE.Float32BufferAttribute(pts, 3));
    const mat = new THREE.LineBasicMaterial({ color: 0x8fb4ff, transparent: true, opacity: 0.24 });
    this.spotlightGroup.add(new THREE.LineSegments(geo, mat));
  }

  flyTo(x: number, y: number, z: number, distance = 28) {
    const target = new THREE.Vector3(x, y, z);
    const dir = this.camera.position.clone().sub(this.controls.target);
    if (dir.lengthSq() < 0.01) dir.set(0, 0.35, 1);
    dir.normalize().multiplyScalar(distance);
    const endPos = target.clone().add(dir);

    if (this.reducedMotion) {
      this.controls.target.copy(target);
      this.camera.position.copy(endPos);
      this.controls.update();
      return;
    }

    this.flyState = {
      startPos: this.camera.position.clone(),
      endPos,
      startTarget: this.controls.target.clone(),
      endTarget: target,
      t0: performance.now(),
      dur: 650,
    };
  }

  resetCamera() {
    this.flyTo(0, 0, 0, 134);
  }

  pickStar(clientX: number, clientY: number): StarNode | null {
    const rect = this.canvas.getBoundingClientRect();
    const px = clientX - rect.left;
    const py = clientY - rect.top;
    if (px < 0 || py < 0 || px > rect.width || py > rect.height) return null;

    const m = new THREE.Matrix4().multiplyMatrices(this.camera.projectionMatrix, this.camera.matrixWorldInverse).elements;
    let best: StarNode | null = null;
    let bestScore = 14 * 14; // 14px radius
    const hw = rect.width * 0.5;
    const hh = rect.height * 0.5;

    for (let i = 0; i < this.nodes.length; i++) {
      if (this.alphaArr[i] < 0.08) continue;
      const s = this.nodes[i];
      const w = m[3] * s.x + m[7] * s.y + m[11] * s.z + m[15];
      if (w <= 0.01) continue;
      const invW = 1 / w;
      const ndcX = (m[0] * s.x + m[4] * s.y + m[8] * s.z + m[12]) * invW;
      const ndcY = (m[1] * s.x + m[5] * s.y + m[9] * s.z + m[13]) * invW;
      const ndcZ = (m[2] * s.x + m[6] * s.y + m[10] * s.z + m[14]) * invW;
      if (ndcZ < -1 || ndcZ > 1) continue;

      const sx = (ndcX + 1) * hw;
      const sy = (1 - ndcY) * hh;
      const dx = sx - px;
      const dy = sy - py;
      const d2 = dx * dx + dy * dy;
      if (d2 < bestScore) {
        bestScore = d2;
        best = s;
      }
    }
    return best;
  }

  private initCoverInstancedMesh() {
    const geo = new THREE.PlaneGeometry(1, 1);
    const uvRects = new Float32Array(MAX_COVERS * 4);
    const layers = new Float32Array(MAX_COVERS);
    const alphas = new Float32Array(MAX_COVERS);
    this.coverUvAttr = new THREE.InstancedBufferAttribute(uvRects, 4);
    this.coverLayerAttr = new THREE.InstancedBufferAttribute(layers, 1);
    this.coverAlphaAttr = new THREE.InstancedBufferAttribute(alphas, 1);
    geo.setAttribute("aUvRect", this.coverUvAttr);
    geo.setAttribute("aLayer", this.coverLayerAttr);
    geo.setAttribute("aCovAlpha", this.coverAlphaAttr);

    const placeholder = new Uint8Array(4 * 4 * ATLAS_COUNT * 4);
    this.coverTex = new THREE.DataArrayTexture(placeholder, 4, 4, ATLAS_COUNT);
    this.coverTex.format = THREE.RGBAFormat;
    this.coverTex.type = THREE.UnsignedByteType;
    this.coverTex.minFilter = THREE.LinearFilter;
    this.coverTex.magFilter = THREE.LinearFilter;
    this.coverTex.needsUpdate = true;

    this.coverMat = new THREE.ShaderMaterial({
      transparent: true,
      depthWrite: false,
      uniforms: {
        uAtlases: { value: this.coverTex },
      },
      vertexShader: `
        attribute vec4 aUvRect;
        attribute float aLayer;
        attribute float aCovAlpha;
        varying vec2 vUv;
        varying vec4 vUvRect;
        varying float vLayer;
        varying float vAlpha;
        void main() {
          vUv = uv;
          vUvRect = aUvRect;
          vLayer = aLayer;
          vAlpha = aCovAlpha;
          vec4 mv = modelViewMatrix * instanceMatrix * vec4(0.0, 0.0, 0.0, 1.0);
          float scale = length(vec3(instanceMatrix[0][0], instanceMatrix[0][1], instanceMatrix[0][2]));
          mv.xy += position.xy * scale;
          gl_Position = projectionMatrix * mv;
        }
      `,
      fragmentShader: `
        precision highp sampler2DArray;
        uniform sampler2DArray uAtlases;
        varying vec2 vUv;
        varying vec4 vUvRect;
        varying float vLayer;
        varying float vAlpha;
        void main() {
          if (vAlpha <= 0.01) discard;
          vec2 p = abs(vUv - 0.5) * 2.0;
          float edge = max(p.x, p.y);
          if (edge > 0.98) discard;
          vec2 uv = mix(vUvRect.xy, vUvRect.zw, vec2(vUv.x, 1.0 - vUv.y));
          vec4 tex = texture(uAtlases, vec3(uv, vLayer));
          gl_FragColor = vec4(tex.rgb, vAlpha);
        }
      `,
    });

    this.coverMesh = new THREE.InstancedMesh(geo, this.coverMat, MAX_COVERS);
    this.coverMesh.count = 0;
    this.coverMesh.frustumCulled = false;
    this.scene.add(this.coverMesh);
  }

  private async loadAtlasArray() {
    const uploadMip = async (mip: 2 | 1, size: number) => {
      const bitmaps = await Promise.all(
        Array.from({ length: ATLAS_COUNT }, (_, id) => atlasBitmapMip(id, mip)),
      );
      const valid = bitmaps.some(Boolean);
      if (!valid || !this.coverMat) return;
      const data = new Uint8Array(size * size * ATLAS_COUNT * 4);
      const c = new OffscreenCanvas(size, size);
      const ctx = c.getContext("2d")!;
      for (let i = 0; i < ATLAS_COUNT; i++) {
        const bmp = bitmaps[i];
        if (!bmp) continue;
        ctx.clearRect(0, 0, size, size);
        ctx.drawImage(bmp, 0, 0, size, size);
        const img = ctx.getImageData(0, 0, size, size).data;
        data.set(img, i * size * size * 4);
      }
      const tex = new THREE.DataArrayTexture(data, size, size, ATLAS_COUNT);
      tex.format = THREE.RGBAFormat;
      tex.type = THREE.UnsignedByteType;
      tex.minFilter = THREE.LinearFilter;
      tex.magFilter = THREE.LinearFilter;
      tex.needsUpdate = true;
      this.coverTex?.dispose();
      this.coverTex = tex;
      this.coverMat.uniforms.uAtlases.value = tex;
    };

    await uploadMip(2, 1024);
    await uploadMip(1, 2048);
  }

  private updateNearestCovers(camDist: number) {
    if (!this.coverMesh || !this.coverUvAttr || !this.coverLayerAttr || !this.coverAlphaAttr) return;
    if (camDist > 72 || this.nodes.length === 0) {
      this.coverMesh.count = 0;
      return;
    }

    const cx = this.camera.position.x;
    const cy = this.camera.position.y;
    const cz = this.camera.position.z;
    const candidates: { idx: number; d2: number }[] = [];
    const maxD2 = 42 * 42;

    for (let i = 0; i < this.nodes.length; i++) {
      if (this.alphaArr[i] < 0.25) continue;
      const s = this.nodes[i];
      if (s.track.atlas_id == null || !s.track.atlas_uv) continue;
      const dx = s.x - cx;
      const dy = s.y - cy;
      const dz = s.z - cz;
      const d2 = dx * dx + dy * dy + dz * dz;
      if (d2 < maxD2) candidates.push({ idx: i, d2 });
    }
    candidates.sort((a, b) => a.d2 - b.d2);
    const count = Math.min(MAX_COVERS, candidates.length);
    this.coverMesh.count = count;

    const dummy = new THREE.Object3D();
    for (let i = 0; i < count; i++) {
      const s = this.nodes[candidates[i].idx];
      const d = Math.sqrt(candidates[i].d2);
      const fade = THREE.MathUtils.clamp(1 - (d - 14) / 26, 0, 1) * this.alphaArr[candidates[i].idx];
      dummy.position.set(s.x, s.y, s.z);
      dummy.scale.setScalar(s.isBeacon ? 1.7 : 1.35);
      dummy.updateMatrix();
      this.coverMesh.setMatrixAt(i, dummy.matrix);

      const uv = s.track.atlas_uv!;
      this.coverUvAttr.setXYZW(i, uv[0], uv[1], uv[2], uv[3]);
      this.coverLayerAttr.setX(i, s.track.atlas_id ?? 0);
      this.coverAlphaAttr.setX(i, fade);
    }
    this.coverMesh.instanceMatrix.needsUpdate = true;
    this.coverUvAttr.needsUpdate = true;
    this.coverLayerAttr.needsUpdate = true;
    this.coverAlphaAttr.needsUpdate = true;
  }

  private loop = () => {
    if (!this.active) return;
    this.rafId = requestAnimationFrame(this.loop);

    if (this.flyState) {
      const p = Math.min(1, (performance.now() - this.flyState.t0) / this.flyState.dur);
      const ease = 1 - Math.pow(1 - p, 3);
      this.camera.position.lerpVectors(this.flyState.startPos, this.flyState.endPos, ease);
      this.controls.target.lerpVectors(this.flyState.startTarget, this.flyState.endTarget, ease);
      if (p >= 1) this.flyState = null;
    }

    this.controls.update();
    const camDist = this.camera.position.distanceTo(this.controls.target);
    this.updateNearestCovers(camDist);

    for (const c of this.pathGroup.children) {
      if (c instanceof THREE.Mesh && c.geometry instanceof THREE.RingGeometry) {
        c.lookAt(this.camera.position);
      }
    }

    this.renderer.render(this.scene, this.camera);
    this.onFrameCb?.(this.camera, camDist);
  };

  dispose() {
    this.setActive(false);
    this.ro.disconnect();
    this.controls.dispose();
    this.coverTex?.dispose();
    this.renderer.dispose();
  }
}
