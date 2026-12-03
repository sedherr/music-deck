// Stage 4 placeholder: 2-Deck Screw-to-Slush Pirate Radio.

export class RadioView {
  readonly el = document.createElement("section");

  constructor() {
    this.el.className = "stage-placeholder";
    this.el.setAttribute("aria-label", "Pirate Radio");
    this.el.innerHTML = `
      <div class="ph-card">
        <p class="ph-kicker">Stage 4</p>
        <h1 class="ph-title">Pirate Radio</h1>
        <p class="ph-body">A two-deck, SL-1200-style varispeed station that slows tracks into screw tempo and
        blends them. Key shifts follow the pitch (12·log₂ r on the Camelot wheel), bass is swapped below 120 Hz,
        and output is limited to −14 LUFS / −1.0 dBTP. A CRT/VFD tuner sits on top, with shortwave bumpers
        between tracks.</p>
        <ul class="ph-list">
          <li>Linkwitz-Riley &lt;120 Hz bass-swap · 2:1 half-time folding</li>
          <li>5.0★ arc anchors · 0.5★ hard ban</li>
          <li>Optional stream tee for Tailscale / mobile</li>
        </ul>
      </div>`;
  }

  mount(host: HTMLElement) {
    host.append(this.el);
  }
}
