// Two braided ribbons. Cache the fine strands and animate only the travelling lights.
function artwork() {
  const c = $('canvas'),
    ctx = c.getContext('2d'),
    { sin, cos, PI } = Math;
  const base = document.createElement('canvas');
  base.width = c.width;
  base.height = c.height;
  const g = base.getContext('2d');
  g.globalCompositeOperation = 'lighter';
  const point = (a, v) => {
    const x = 238 * cos(a),
      y = 91 * sin(a * 2),
      twist = a * 3 + v * 0.85;
    return [750 + x + 29 * cos(twist) * v + v * 18, 193 + y + v * (30 + 22 * sin(twist))];
  };
  const grad = g.createLinearGradient(460, 0, 1040, 0);
  grad.addColorStop(0, '#33d7ff');
  grad.addColorStop(0.46, '#468bff');
  grad.addColorStop(1, '#aa65ff');
  g.strokeStyle = g.fillStyle = grad;
  let seed = 773;
  function rand() {
    seed = (seed * 16807) % 2147483647;
    return seed / 2147483647;
  }
  for (let i = 0; i < 74; i++) {
    let v = i / 37 - 1;
    g.beginPath();
    for (let j = 0; j <= 520; j++) {
      const a = (PI * j) / 260,
        [x, y] = point(a, v);
      g.lineTo(x, y);
      if (rand() < 0.13) {
        g.globalAlpha = rand() * 0.75;
        g.fillRect(x + rand() * 8, y + rand() * 6, 2, 2);
      }
    }
    g.lineWidth = i % 12 ? 1 : 2.5;
    g.globalAlpha = i % 12 ? 0.16 : 0.6;
    g.stroke();
  }
  for (let i = 0; i < 1250; i++) {
    const [x, y] = point(rand() * PI * 2, rand() * 2 - 1),
      s = rand() * 3;
    g.globalAlpha = rand() * 0.7;
    g.fillRect(x + (rand() - 0.5) * 250, y + (rand() - 0.5) * 120, s, s);
  }
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  let last = -100;
  function frame(ms) {
    if (!reduced && !el('hero').hidden && page === 'chat') requestAnimationFrame(frame);
    if (ms - last < 42) return;
    last = ms;
    ctx.clearRect(0, 0, c.width, c.height);
    ctx.globalAlpha = 0.5;
    ctx.filter = 'blur(22px)';
    ctx.drawImage(base, 0, 0);
    ctx.filter = 'none';
    ctx.globalAlpha = 1;
    ctx.drawImage(base, 0, 0);
    for (let i = 0; i < 6; i++) {
      const [x, y] = point(ms * 0.00056 + (i * PI) / 3, sin(i) * 0.82);
      const glow = ctx.createRadialGradient(x, y, 0, x, y, 30);
      glow.addColorStop(0, '#fff');
      glow.addColorStop(0.14, '#c0efff');
      glow.addColorStop(1, '#618aff00');
      ctx.fillStyle = glow;
      ctx.fillRect(x - 30, y - 30, 60, 60);
    }
  }
  frame(0);
  new MutationObserver(() => {
    if (!el('hero').hidden && !reduced && page === 'chat') requestAnimationFrame(frame);
  }).observe(el('hero'), { attributes: true, attributeFilter: ['hidden'] });
}
