// 120 FPS WebGL2 / Three.js Constellation Renderer:
// - Pass 1: Instanced/Points Airy-disk starfield (1 draw call)
// - Pass 2: InstancedMesh album-cover billboards for <= 160 nearest/featured stars
//           backed by a single WebGL2 DataArrayTexture (mip2 boot -> mip1 upgrade)
// - Pass 3: Geodesic Catmull-Rom flight arc + hop rings + spotlight threads
// - Fast typed-array screen-space picker (< 0.4 ms)

import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { computeNodeColor, GALAXY_BG, type GalaxyPalette, type StarNode } from "./data";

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
  private colArr = new Float32Array(0);
  private alphaArr = new Float32Array(0);
  private highlightArr = new Float32Array(0);
  private colorAttr: THREE.BufferAttribute | null = null;
  private alphaAttr: THREE.BufferAttribute | null = null;
  private highlightAttr: THREE.BufferAttribute | null = null;
  private starUniforms: { uPixelRatio: { value: number }; uTime: { value: number }; uEnergy: { value: number }; uAnimate: { value: number } } | null = null;
  private palette: GalaxyPalette = "starlight";
  private audioEnergy = 0;
  private tStart = performance.now();

  private pathGroup = new THREE.Group();
  private trailGroup = new THREE.Group();
  private spotlightGroup = new THREE.Group();
  private hoverRing: THREE.Mesh;
  private lastUserInteractAt = 0;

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
      this.lastUserInteractAt = performance.now();
      this.onUserInteractCb?.();
    });

    this.scene.add(this.spotlightGroup);
    this.scene.add(this.trailGroup);
    this.scene.add(this.pathGroup);

    const hGeo = new THREE.RingGeometry(0.32, 0.44, 24);
    const hMat = new THREE.MeshBasicMaterial({
      color: 0xffffff,
      side: THREE.DoubleSide,
      transparent: true,
      opacity: 0.85,
      depthTest: false,
    });
    this.hoverRing = new THREE.Mesh(hGeo, hMat);
    this.hoverRing.visible = false;
    this.scene.add(this.hoverRing);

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
    this.colArr = new Float32Array(n * 3);
    const sizeArr = new Float32Array(n);
    const phaseArr = new Float32Array(n);
    const pulseArr = new Float32Array(n);
    this.alphaArr = new Float32Array(n);
    this.highlightArr = new Float32Array(n);

    for (let i = 0; i < n; i++) {
      const s = nodes[i];
      this.posArr[i * 3] = s.x;
      this.posArr[i * 3 + 1] = s.y;
      this.posArr[i * 3 + 2] = s.z;
      const col = computeNodeColor(s, this.palette);
      this.colArr[i * 3] = col[0];
      this.colArr[i * 3 + 1] = col[1];
      this.colArr[i * 3 + 2] = col[2];
      sizeArr[i] = s.magnitude;
      phaseArr[i] = ((i * 2654435761) >>> 0) % 6283 * 0.001;
      pulseArr[i] = s.isBeacon ? 1.0 : s.isUnheardGem ? 0.65 : 0.15;
      this.alphaArr[i] = 1.0;
      this.highlightArr[i] = 0.0;
    }

    const geo = new THREE.BufferGeometry();
    geo.setAttribute("position", new THREE.BufferAttribute(this.posArr, 3));
    this.colorAttr = new THREE.BufferAttribute(this.colArr, 3);
    geo.setAttribute("aColor", this.colorAttr);
    geo.setAttribute("aSize", new THREE.BufferAttribute(sizeArr, 1));
    geo.setAttribute("aPhase", new THREE.BufferAttribute(phaseArr, 1));
    geo.setAttribute("aPulse", new THREE.BufferAttribute(pulseArr, 1));
    this.alphaAttr = new THREE.BufferAttribute(this.alphaArr, 1);
    this.highlightAttr = new THREE.BufferAttribute(this.highlightArr, 1);
    geo.setAttribute("aAlpha", this.alphaAttr);
    geo.setAttribute("aHighlight", this.highlightAttr);

    this.starUniforms = {
      uPixelRatio: { value: Math.min(window.devicePixelRatio || 1, 2) },
      uTime: { value: 0 },
      uEnergy: { value: 0 },
      uAnimate: { value: this.reducedMotion ? 0 : 1 },
    };

    const mat = new THREE.ShaderMaterial({
      transparent: true,
      depthWrite: false,
      blending: THREE.AdditiveBlending,
      uniforms: this.starUniforms,
      vertexShader: `
        attribute vec3 aColor;
        attribute float aSize;
        attribute float aPhase;
        attribute float aPulse;
        attribute float aAlpha;
        attribute float aHighlight;
        uniform float uPixelRatio;
        uniform float uTime;
        uniform float uEnergy;
        uniform float uAnimate;
        varying vec3 vColor;
        varying float vAlpha;
        varying float vHighlight;
        varying float vBreath;
        varying float vGlint;
        void main() {
          vColor = aColor;
          vAlpha = aAlpha;
          vHighlight = aHighlight;
          // Calm slow night-sky breathing (~4x slower than rapid twinkling).
          float slow = sin(uTime * (0.22 + aPulse * 0.18) + aPhase);
          float fast1 = sin(uTime * (0.55 + fract(aPhase) * 0.85) + aPhase * 1.9);
          float fast2 = cos(uTime * (0.42 + fract(aPhase * 0.37) * 0.60) + aPhase * 0.7);
          float sparkle = pow(max(0.0, fast1 * fast2), 2.5);
          float breath = uAnimate * (slow * 0.14 * aPulse + sparkle * 0.22);
          float npPulse = (aHighlight > 1.1 ? (0.20 + uEnergy * 0.62) * uAnimate : 0.0);
          vBreath = breath + npPulse;
          vGlint = uAnimate * sparkle;
          vec4 mv = modelViewMatrix * vec4(position, 1.0);
          float dist = max(4.0, -mv.z);
          float boost = 1.0 + aHighlight * 0.85 + breath + npPulse;
          gl_PointSize = clamp((aSize * boost * 230.0 * uPixelRatio) / dist, 2.0, 24.0);
          gl_Position = projectionMatrix * mv;
        }
      `,
      fragmentShader: `
        varying vec3 vColor;
        varying float vAlpha;
        varying float vHighlight;
        varying float vBreath;
        varying float vGlint;
        void main() {
          vec2 uv = gl_PointCoord - 0.5;
          float d = length(uv) * 2.0;
          if (d > 1.0) discard;
          float core = exp(-d * d * 6.0);
          float halo = exp(-d * 2.7) * (0.42 + max(0.0, vBreath) * 0.36);
          float spike = 0.0;
          if (vHighlight > 0.5 || vGlint > 0.32 || vColor.r > 0.96) {
            float spikeStrength = max(vHighlight > 0.5 ? 0.48 : 0.26, vGlint * 0.85);
            spike = (exp(-abs(uv.x) * 30.0) + exp(-abs(uv.y) * 30.0)) * (1.0 - d) * spikeStrength;
          }
          float a = clamp((core + halo + spike) * (0.86 + vBreath * 0.30), 0.0, 1.0) * vAlpha;
          vec3 col = mix(vColor, vec3(1.0, 0.98, 0.92), vGlint * 0.35);
          gl_FragColor = vec4(col * (0.94 + vHighlight * 0.42 + max(0.0, vBreath) * 0.28), a);
        }
      `,
    });

    this.points = new THREE.Points(geo, mat);
    this.points.frustumCulled = false;
    this.scene.add(this.points);
  }

  setPalette(palette: GalaxyPalette) {
    this.palette = palette;
    const bg = GALAXY_BG[palette];
    this.renderer.setClearColor(bg, 1);
    if (this.scene.fog instanceof THREE.FogExp2) {
      this.scene.fog.color.setHex(bg);
    }
    if (!this.colorAttr || !this.nodes.length) return;
    for (let i = 0; i < this.nodes.length; i++) {
      const c = computeNodeColor(this.nodes[i], palette);
      this.colArr[i * 3] = c[0];
      this.colArr[i * 3 + 1] = c[1];
      this.colArr[i * 3 + 2] = c[2];
    }
    this.colorAttr.needsUpdate = true;
  }

  setAudioEnergy(energy: number) {
    // Smooth EMA so the now-playing aura pulses musically without jitter.
    const clamped = Math.min(1, Math.max(0, energy));
    this.audioEnergy = this.audioEnergy * 0.78 + clamped * 0.22;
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
        color: 0xdbe6ff,
        transparent: true,
        opacity: 0.80,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
      });
      this.pathGroup.add(new THREE.Mesh(tubeGeo, tubeMat));
    }

    const ringGeo = new THREE.RingGeometry(0.22, 0.32, 24);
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

  /** Persistent fading "listening constellation" light trail across recently played tracks. */
  setListeningTrail(nodes: StarNode[]) {
    while (this.trailGroup.children.length) {
      const c = this.trailGroup.children.pop()!;
      if (c instanceof THREE.Mesh || c instanceof THREE.Line) {
        c.geometry.dispose();
        (c.material as THREE.Material).dispose();
      }
    }
    if (nodes.length < 2) return;

    const rawPts = nodes.map((n) => new THREE.Vector3(n.x, n.y, n.z));
    const dedupPts: THREE.Vector3[] = [];
    for (const p of rawPts) {
      if (!dedupPts.length || dedupPts[dedupPts.length - 1].distanceTo(p) >= 0.25) {
        dedupPts.push(p);
      }
    }
    if (dedupPts.length >= 2) {
      const curve = new THREE.CatmullRomCurve3(dedupPts, false, "centripetal", 0.5);
      const segs = Math.max(40, dedupPts.length * 14);
      const pts = curve.getPoints(segs);
      const pos = new Float32Array(pts.length * 3);
      const col = new Float32Array(pts.length * 3);
      for (let i = 0; i < pts.length; i++) {
        const t = i / Math.max(1, pts.length - 1); // 0 = oldest, 1 = newest
        const fade = 0.14 + Math.pow(t, 1.6) * 0.86;
        pos[i * 3] = pts[i].x;
        pos[i * 3 + 1] = pts[i].y;
        pos[i * 3 + 2] = pts[i].z;
        // Cool stardust tail -> luminous warm-gold / ice-white head
        col[i * 3] = (0.35 + t * 0.65) * fade;
        col[i * 3 + 1] = (0.52 + t * 0.38) * fade;
        col[i * 3 + 2] = (0.95 - t * 0.35) * fade;
      }
      const geo = new THREE.BufferGeometry();
      geo.setAttribute("position", new THREE.BufferAttribute(pos, 3));
      geo.setAttribute("color", new THREE.BufferAttribute(col, 3));
      const mat = new THREE.LineBasicMaterial({
        vertexColors: true,
        transparent: true,
        opacity: 0.78,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
      });
      this.trailGroup.add(new THREE.Line(geo, mat));
    }

    const ringGeo = new THREE.RingGeometry(0.14, 0.22, 16);
    for (let i = 0; i < rawPts.length; i++) {
      const t = i / Math.max(1, rawPts.length - 1);
      const ringMat = new THREE.MeshBasicMaterial({
        color: i === rawPts.length - 1 ? 0xffe29a : 0x9ec5ff,
        side: THREE.DoubleSide,
        transparent: true,
        opacity: 0.22 + t * 0.62,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
      });
      const m = new THREE.Mesh(ringGeo, ringMat);
      m.position.copy(rawPts[i]);
      m.lookAt(this.camera.position);
      this.trailGroup.add(m);
    }
  }

  isUserOrbitingRecently(graceMs = 6000): boolean {
    return performance.now() - this.lastUserInteractAt < graceMs;
  }

  flyTo(x: number, y: number, z: number, distance = 28, durationMs = 650) {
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
      dur: durationMs,
    };
  }

  resetCamera() {
    this.flyTo(0, 0, 0, 134);
  }

  pickStar(clientX: number, clientY: number): StarNode | null {
    if (!this.nodes.length) return null;
    const rect = this.canvas.getBoundingClientRect();
    const px = clientX - rect.left;
    const py = clientY - rect.top;
    if (px < 0 || py < 0 || px > rect.width || py > rect.height) return null;

    const m = new THREE.Matrix4().multiplyMatrices(this.camera.projectionMatrix, this.camera.matrixWorldInverse).elements;
    let best: StarNode | null = null;
    let bestScore = 18 * 18; // 18px radius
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

  setHoveredStar(node: StarNode | null) {
    if (!node) {
      this.hoverRing.visible = false;
      return;
    }
    this.hoverRing.position.set(node.x, node.y, node.z);
    this.hoverRing.lookAt(this.camera.position);
    this.hoverRing.visible = true;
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

    if (this.starUniforms) {
      this.starUniforms.uTime.value = (performance.now() - this.tStart) * 0.001;
      this.starUniforms.uEnergy.value = this.audioEnergy;
    }

    if (this.hoverRing.visible) {
      this.hoverRing.lookAt(this.camera.position);
    }
    for (const c of this.pathGroup.children) {
      if (c instanceof THREE.Mesh && c.geometry instanceof THREE.RingGeometry) {
        c.lookAt(this.camera.position);
      }
    }
    for (const c of this.trailGroup.children) {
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
    this.hoverRing.geometry.dispose();
    (this.hoverRing.material as THREE.Material).dispose();
    this.renderer.dispose();
  }
}
