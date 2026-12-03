// Stage 3 placeholder: 3D CLAP Sonic Galaxy.

export class GalaxyView {
  readonly el = document.createElement("section");

  constructor() {
    this.el.className = "stage-placeholder";
    this.el.setAttribute("aria-label", "3D Galaxy");
    this.el.innerHTML = `
      <div class="ph-card">
        <p class="ph-kicker">Stage 3</p>
        <h1 class="ph-title">3D CLAP Sonic Galaxy</h1>
        <p class="ph-body">A 120 FPS instanced-mesh constellation of the library built from music-core
        cover atlases and 512-D CLAP embeddings. 5.0★ tracks glow as gold beacons, 0.5★ tracks dim and repel,
        and geodesic paths are drawn between stars. Hover previews will play through the Rust engine.</p>
        <ul class="ph-list">
          <li>Three.js / WebGL instanced constellation</li>
          <li>CSLS 8-hop geodesic routing</li>
          <li>Hover audio via the Rust DAC owner — no WebAudio</li>
        </ul>
      </div>`;
  }

  mount(host: HTMLElement) {
    host.append(this.el);
  }
}
