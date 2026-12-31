// Eye drawing helpers for the new-task kitten photo.
// Draws realistic amber-brown eyes only inside the two measured eye openings, so
// the rest of the photo stays untouched. Geometry lives in the photo's native
// 1254px coordinate space; drawEyes applies that space to any square target
// canvas, supports expression lids/pupil dilation, and the mascot controller
// owns all gaze, blink and expression scheduling.
(function () {
  'use strict';

  const IMAGE_SIZE = 1254;
  const EYE_ROTATION_DEG = -18;
  const TAU = Math.PI * 2;

  // Measured eye openings in the source photo. Rotation follows the CSS
  // transform convention, so -18 matches rotate(-18deg).
  const EYES = Object.freeze([
    Object.freeze({
      id: 'left',
      cx: 517,
      cy: 627,
      rx: 84,
      ry: 59,
      rotation: EYE_ROTATION_DEG,
    }),
    Object.freeze({
      id: 'right',
      cx: 858,
      cy: 512,
      rx: 72,
      ry: 59,
      rotation: EYE_ROTATION_DEG,
    }),
  ]);

  // Maximum iris travel in source pixels. At the portrait canvas size this is
  // subtle, but clearly visible when tracking.
  const GAZE_RANGE = Object.freeze({ x: 24, y: 13 });
  const FUR_PAD = 30;
  // Above this lid amount a squint would read as a full blink rather than a
  // relaxed half-closed eye.
  const SQUINT_LID = 0.48;
  // Pupil scale at full dilation; keeps the pupil comfortably inside the iris.
  const DILATION_PUPIL = 0.18;

  function clamp(value, min, max) {
    if (!Number.isFinite(value)) return 0;
    return Math.max(min, Math.min(max, value));
  }

  function gazeOffset(gaze) {
    return {
      x: clamp(gaze && gaze.x, -1, 1) * GAZE_RANGE.x,
      y: clamp(gaze && gaze.y, -1, 1) * GAZE_RANGE.y,
    };
  }

  function easeInOut(t) {
    return t * t * (3 - 2 * t);
  }

  // Natural blink envelope: quick close, brief hold, softer reopen. Returns
  // 0 when open, 1 when fully closed, for normalized time in [0, 1).
  function blinkAmount(t) {
    if (!(t > 0) || t >= 1) return 0;
    if (t < 0.3) return easeInOut(t / 0.3);
    if (t < 0.46) return 1;
    return 1 - easeInOut((t - 0.46) / 0.54);
  }

  // Sample fur pixels just above the eye into an offscreen patch. The patch is
  // later clipped to the eye outline to form textured eyelids during a blink.
  function makeFurPatch(image, eye) {
    const width = Math.round(eye.rx * 2 + FUR_PAD * 2);
    const height = Math.round(eye.ry * 2 + FUR_PAD * 2);
    const patch = document.createElement('canvas');
    patch.width = width;
    patch.height = height;
    const context = patch.getContext('2d');
    if (!context) return null;
    let sx = Math.round(eye.cx - width / 2);
    let sy = Math.round(eye.cy - eye.ry - height - 8);
    // Fall back to fur below the eye if the brow crop would leave the photo.
    if (sy < 0) sy = Math.round(eye.cy + eye.ry + 8);
    sx = Math.round(clamp(sx, 0, IMAGE_SIZE - width));
    sy = Math.round(clamp(sy, 0, IMAGE_SIZE - height));
    context.drawImage(image, sx, sy, width, height, 0, 0, width, height);
    return { canvas: patch, width, height };
  }

  function fillFurPatch(context, fur, eye) {
    if (!fur) {
      context.fillStyle = '#7c8999';
      context.fillRect(
        -eye.rx - FUR_PAD,
        -eye.ry - FUR_PAD,
        eye.rx * 2 + FUR_PAD * 2,
        eye.ry * 2 + FUR_PAD * 2,
      );
      return;
    }
    context.drawImage(fur.canvas, -eye.rx - FUR_PAD, -eye.ry - FUR_PAD, fur.width, fur.height);
  }

  function drawIrisFibers(context, cx, cy, radius, seed) {
    const count = 34;
    context.save();
    context.lineCap = 'round';
    for (let i = 0; i < count; i += 1) {
      // Deterministic jitter keeps the texture stable between frames.
      const jitter = (((i * 37 + seed * 11) % 13) / 13 - 0.5) * 0.12;
      const angle = (i / count) * TAU + jitter;
      const inner = radius * (0.36 + ((i * 17 + seed) % 7) * 0.012);
      const outer = radius * (0.84 + ((i * 29 + seed) % 5) * 0.014);
      const light = i % 3 === 0;
      // Muted, low-contrast fibers avoid the bright starburst look of saturated amber.
      context.strokeStyle = light ? 'rgba(196, 158, 112, 0.13)' : 'rgba(52, 30, 18, 0.17)';
      context.lineWidth = light ? radius * 0.026 : radius * 0.022;
      context.beginPath();
      context.moveTo(cx + Math.cos(angle) * inner, cy + Math.sin(angle) * inner);
      context.lineTo(cx + Math.cos(angle) * outer, cy + Math.sin(angle) * outer);
      context.stroke();
    }
    context.restore();
  }

  function drawOpenEye(context, eye, gaze, fur, index, dilation) {
    const rotation = (eye.rotation * Math.PI) / 180;
    // A larger iris fills more of the opening for a softer baby-kitten look.
    const irisRadius = eye.ry * 1.24;
    const pupilGrow = 1 + clamp(dilation, 0, 1) * DILATION_PUPIL;
    const offset = gazeOffset(gaze);
    // The 3D controller supplies gaze with positive y pointing up, while Canvas
    // local y grows downward. Flip y exactly once here (gazeOffset keeps raw
    // units) so the gaze lands in Canvas coordinates before frame rotation.
    const gazeY = -offset.y;
    // Rotate the screen-space gaze into the eye's local frame so both rotated
    // eyes look toward the same page point.
    const ix = offset.x * Math.cos(rotation) + gazeY * Math.sin(rotation);
    const iy = -offset.x * Math.sin(rotation) + gazeY * Math.cos(rotation);

    context.save();
    context.translate(eye.cx, eye.cy);
    context.rotate(rotation);
    // Everything drawn below is clipped to the measured eye opening.
    context.beginPath();
    context.ellipse(0, 0, eye.rx, eye.ry, 0, 0, TAU);
    context.clip();

    // Warm dark eye socket replaces the static pixels from the photo.
    context.fillStyle = '#140b07';
    context.fillRect(-eye.rx, -eye.ry, eye.rx * 2, eye.ry * 2);
    const iris = context.createRadialGradient(ix, iy, irisRadius * 0.1, ix, iy, irisRadius);
    // Muted brown-amber stops keep the iris natural instead of glowing yellow.
    iris.addColorStop(0, '#2f1e14');
    iris.addColorStop(0.34, '#64412a');
    iris.addColorStop(0.62, '#97613b');
    iris.addColorStop(0.82, '#754628');
    iris.addColorStop(0.94, '#4e2f1c');
    iris.addColorStop(1, '#1c100a');
    context.beginPath();
    context.arc(ix, iy, irisRadius, 0, TAU);
    context.fillStyle = iris;
    context.fill();

    drawIrisFibers(context, ix, iy, irisRadius, index);

    // Dark limbal ring and vertically oval pupil keep the eye feline.
    context.lineWidth = irisRadius * 0.075;
    context.strokeStyle = 'rgba(28, 18, 12, 0.86)';
    context.beginPath();
    context.arc(ix, iy, irisRadius * 0.955, 0, TAU);
    context.stroke();

    // A large, nearly round dark pupil makes the eyes read as a baby kitten.
    const pupilX = irisRadius * 0.61 * pupilGrow;
    const pupilY = irisRadius * 0.64 * pupilGrow;
    const pupil = context.createRadialGradient(ix, iy, 1, ix, iy, pupilY);
    pupil.addColorStop(0, '#070605');
    pupil.addColorStop(0.74, '#0c0a08');
    pupil.addColorStop(1, '#1a120c');
    context.beginPath();
    context.ellipse(ix, iy, pupilX, pupilY, 0, 0, TAU);
    context.fillStyle = pupil;
    context.fill();

    // Soft cool window reflection; catchlights move with the iris, not the eye corner.
    context.save();
    // Wide, faint halo underneath gives the reflection a soft edge.
    context.globalAlpha = 0.22;
    context.fillStyle = '#dbe7f1';
    context.beginPath();
    context.ellipse(
      ix - irisRadius * 0.18,
      iy - irisRadius * 0.22,
      irisRadius * 0.2,
      irisRadius * 0.15,
      -0.55,
      0,
      TAU,
    );
    context.fill();
    context.globalAlpha = 0.78;
    context.fillStyle = '#e6eef5';
    context.beginPath();
    context.ellipse(
      ix - irisRadius * 0.18,
      iy - irisRadius * 0.22,
      irisRadius * 0.145,
      irisRadius * 0.1,
      -0.55,
      0,
      TAU,
    );
    context.fill();
    context.globalAlpha = 0.36;
    context.fillStyle = '#dbe7f1';
    context.beginPath();
    context.arc(ix + irisRadius * 0.2, iy + irisRadius * 0.24, irisRadius * 0.055, 0, TAU);
    context.fill();
    context.restore();

    // Soft upper-lid shadow adds depth without whitening the eye.
    const shadow = context.createLinearGradient(0, -eye.ry, 0, eye.ry * 0.15);
    shadow.addColorStop(0, 'rgba(8, 4, 2, 0.62)');
    shadow.addColorStop(0.55, 'rgba(8, 4, 2, 0.18)');
    shadow.addColorStop(1, 'rgba(8, 4, 2, 0)');
    context.fillStyle = shadow;
    context.fillRect(-eye.rx, -eye.ry, eye.rx * 2, eye.ry * 2);

    // Dark inner rim blends the overlay into the photographed fur.
    context.strokeStyle = 'rgba(22, 12, 7, 0.78)';
    context.lineWidth = Math.max(2, eye.ry * 0.055);
    context.beginPath();
    context.ellipse(0, 0, eye.rx - 1.5, eye.ry - 1.5, 0, 0, TAU);
    context.stroke();
    context.restore();
  }

  // Curved fur-textured upper and lower lids close over the rendered eye.
  // amount is 0 (open) to 1 (closed).
  function drawLids(context, eye, amount, fur) {
    if (amount <= 0.001) return;
    const rotation = (eye.rotation * Math.PI) / 180;
    context.save();
    context.translate(eye.cx, eye.cy);
    context.rotate(rotation);
    context.beginPath();
    context.ellipse(0, 0, eye.rx, eye.ry, 0, 0, TAU);
    context.clip();

    // Upper lid: apex travels from the top edge to below the opening.
    const upperApex = -eye.ry + eye.ry * 2.12 * amount;
    const upperControl = upperApex * 2;
    context.save();
    context.beginPath();
    context.moveTo(-eye.rx, 0);
    context.quadraticCurveTo(0, upperControl, eye.rx, 0);
    context.lineTo(eye.rx, -eye.ry * 1.4);
    context.lineTo(-eye.rx, -eye.ry * 1.4);
    context.closePath();
    context.clip();
    fillFurPatch(context, fur, eye);
    context.restore();

    context.strokeStyle = `rgba(26, 15, 9, ${(0.45 + amount * 0.35).toFixed(3)})`;
    context.lineWidth = Math.max(1.2, eye.ry * 0.05);
    context.beginPath();
    context.moveTo(-eye.rx, 0);
    context.quadraticCurveTo(0, upperControl, eye.rx, 0);
    context.stroke();

    // Lower lid rises later in the blink; together the lids fully cover the eye.
    const lowerLift = Math.max(0, (amount - 0.3) / 0.7);
    if (lowerLift > 0) {
      const lowerApex = eye.ry - eye.ry * 1.02 * lowerLift;
      const lowerControl = lowerApex * 2;
      context.save();
      context.beginPath();
      context.moveTo(-eye.rx, 0);
      context.quadraticCurveTo(0, lowerControl, eye.rx, 0);
      context.lineTo(eye.rx, eye.ry * 1.4);
      context.lineTo(-eye.rx, eye.ry * 1.4);
      context.closePath();
      context.clip();
      fillFurPatch(context, fur, eye);
      context.restore();
    }

    // A curved closed-lid crease reads clearly at the bottom of the blink.
    if (amount > 0.65) {
      const crease = (amount - 0.65) / 0.35;
      context.strokeStyle = `rgba(22, 13, 9, ${(0.75 * crease).toFixed(3)})`;
      context.lineWidth = Math.max(1.5, eye.ry * 0.055);
      context.beginPath();
      context.moveTo(-eye.rx * 0.86, eye.ry * 0.08);
      context.quadraticCurveTo(0, eye.ry * 0.36, eye.rx * 0.86, eye.ry * 0.08);
      context.stroke();
    }
    context.restore();
  }

  // Synchronously paint the photo plus both dynamic eyes into a target canvas.
  // The target is drawn at its own size while eye geometry stays in the source
  // photo's 1254 coordinate space, so a 384px texture keeps exact alignment.
  function drawEyes(context, image, options) {
    if (!context || !context.canvas || !image) return false;
    const settings = options || {};
    const width = context.canvas.width;
    const height = context.canvas.height;
    if (!(width > 0) || !(height > 0)) return false;
    const gaze = settings.gaze || { x: 0, y: 0 };
    const blink = clamp(settings.blink, 0, 1);
    const squint = clamp(settings.squint, 0, 1) * SQUINT_LID;
    const winkLeft = clamp(settings.winkLeft, 0, 1);
    const winkRight = clamp(settings.winkRight, 0, 1);
    const dilation = clamp(settings.dilation, 0, 1);
    const furPatches = Array.isArray(settings.furPatches)
      ? settings.furPatches
      : EYES.map((eye) => makeFurPatch(image, eye));

    context.save();
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.clearRect(0, 0, width, height);
    context.drawImage(image, 0, 0, width, height);
    context.setTransform(width / IMAGE_SIZE, 0, 0, height / IMAGE_SIZE, 0, 0);
    for (let i = 0; i < EYES.length; i += 1) {
      const eye = EYES[i];
      drawOpenEye(context, eye, gaze, furPatches[i], i, dilation);
      // A blink closes both eyes, a squint partly lowers both lids, and a wink
      // closes only the chosen eye. Take the strongest closure for each eye.
      const wink = eye.id === 'left' ? winkLeft : winkRight;
      const closure = Math.max(blink, squint, wink);
      if (closure > 0.001) drawLids(context, eye, closure, furPatches[i]);
    }
    context.restore();
    return true;
  }

  const exported = {
    EYES,
    GAZE_RANGE,
    IMAGE_SIZE,
    blinkAmount,
    drawEyes,
    drawLids,
    drawOpenEye,
    gazeOffset,
    makeFurPatch,
  };
  globalThis.NavoKittenEyes = exported;
  if (typeof module !== 'undefined') module.exports = exported;
})();