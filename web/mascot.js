// Hero kitten controller: mounts the original photo and the anatomical portrait
// canvas, bakes dynamic eyes into a 384px texture, and falls back to the static
// photo until the first successful render. It drives task-input gaze with
// temporary pointer tracking, eased head poses, natural blinking/gesture
// expressions, dragging, petting reactions and visibility pausing.
// Rendering is strictly event-driven: frames are requested only while the head
// is easing or an eyelid is moving, and the loop stops once the kitten settles.
(function () {
  'use strict';

  // Resolve classic-script globals first, then optional CommonJS modules for
  // isolated tests. A missing optional script simply keeps the static photo.
  function resolveScript(globalName, modulePath) {
    if (globalThis[globalName]) return globalThis[globalName];
    if (typeof require !== 'function') return null;
    try {
      return require(modulePath);
    } catch (error) {
      if (error && error.code === 'MODULE_NOT_FOUND') return null;
      throw error;
    }
  }

  const Eyes = resolveScript('NavoKittenEyes', './kitten-eyes.js');
  const Portrait = resolveScript('NavoPortrait', './kitten-portrait.js');
  const TaskGaze = resolveScript('NavoTaskGaze', './task-gaze.js');

  const FALLBACK_IMAGE = '/assets/kitten.png';
  const RENDER_SIZE = 240;
  const BAKE_SIZE = 384;
  const MASCOT_MARKUP = `<span class="mascotFigure"><canvas class="mascotCanvas" width="${RENDER_SIZE}" height="${RENDER_SIZE}" aria-hidden="true"></canvas><img class="mascotFallback" src="${FALLBACK_IMAGE}" alt="" aria-hidden="true" draggable="false"></span>`;

  const DRAG_THRESHOLD = 4;
  const DRAG_TURN_X = 64;
  const DRAG_TURN_Y = 48;
  // Typing and caret activity outrank the pointer for this long after the
  // latest input. After the idle delay the caret stays authoritative until a
  // new deliberate pointer movement arrives; a stale pointer never resumes.
  const TYPING_IDLE_MS = 1200;
  const POINTER_MOVE_THRESHOLD = 2;
  const TASK_ELEMENT_ID = 'task';
  const TASK_EVENT_TYPES = Object.freeze([
    'beforeinput',
    'input',
    'keydown',
    'keyup',
    'select',
    'focus',
    'click',
    'pointerdown',
  ]);
  // Fallback gaze radii are used only when viewport dimensions are unavailable.
  const LOOK_MIN_X = 160;
  const LOOK_MIN_Y = 120;
  const LOOK_EPSILON = 0.002;
  const POSE_EPSILON = 0.02;
  const HEAD_FOLLOW_RATE = 9;
  const BLINK_MIN_MS = 3200;
  const BLINK_SPREAD_MS = 2600;
  const BLINK_DURATION_MS = 280;
  const SLOW_BLINK_CHANCE = 0.35;
  const HAPPY_MS = 900;
  const PARTICLE_MS = 950;
  const BUBBLE_MS = 1250;
  const LINES = ['Meow~', 'Purr purr~', 'Ready when you are!'];
  const GLYPHS = ['♥', '♡', '♥', '✦', '♡'];
  const COLORS = ['#ff9fc2', '#a9c6ff', '#ffc3d7', '#cfe2ff'];

  // Portrait pose limits in degrees, shared with the portrait renderer so both
  // modules clamp to the same envelope. Positive pitch tilts the nose upward.
  // The fallback only applies when the renderer script failed to load, in which
  // case the static photo remains visible.
  const FALLBACK_POSE_LIMITS = Object.freeze({ yaw: 25, pitch: 14, roll: 4 });
  const POSE_LIMITS = Object.freeze({
    yaw:
      Portrait && Portrait.POSE_LIMITS && Number.isFinite(Portrait.POSE_LIMITS.yaw)
        ? Portrait.POSE_LIMITS.yaw
        : FALLBACK_POSE_LIMITS.yaw,
    pitch:
      Portrait && Portrait.POSE_LIMITS && Number.isFinite(Portrait.POSE_LIMITS.pitch)
        ? Portrait.POSE_LIMITS.pitch
        : FALLBACK_POSE_LIMITS.pitch,
    roll:
      Portrait && Portrait.POSE_LIMITS && Number.isFinite(Portrait.POSE_LIMITS.roll)
        ? Portrait.POSE_LIMITS.roll
        : FALLBACK_POSE_LIMITS.roll,
  });
  const POSE_MAX_ROLL =
    Portrait && Number.isFinite(Portrait.POSE_MAX_ROLL) ? Portrait.POSE_MAX_ROLL : 7;

  // Natural reactions cycle on successive clicks or Enter/Space presses. Each
  // lasts roughly a second and fully settles back to the tracking pose.
  const EXPRESSION_CYCLE = Object.freeze(['squint', 'curious', 'wink']);
  const EXPRESSION_DURATIONS = Object.freeze({
    slowBlink: 1150,
    squint: 1100,
    curious: 1300,
    wink: 1020,
  });
  const EXPRESSION_NOD_PITCH = 4;
  const EXPRESSION_WINK_ROLL = 2.5;

  function clamp(value, min, max) {
    if (!Number.isFinite(value)) return 0;
    return Math.max(min, Math.min(max, value));
  }

  function clampLook(look) {
    const source = look || {};
    return {
      x: clamp(source.x, -1, 1),
      y: clamp(source.y, -1, 1),
    };
  }

  // Amplify the normalized pointer ratio as it approaches the edges while
  // staying inside the -1..1 look envelope shared with the safe mesh limits.
  function amplifyPointerRatio(value) {
    const ratio = clamp(value, -1, 1);
    const magnitude = Math.abs(ratio);
    if (!magnitude) return 0;
    return Math.sign(ratio) * (1 - Math.pow(1 - magnitude, 1.5));
  }

  // Map a page pointer to a clamped -1..1 look vector. Positive x points right
  // and positive y points up toward the pointer. Each axis scales against the
  // distance from the kitten to that viewport edge, so both directions reach
  // full range even when the mascot sits near the right edge.
  function normalizePointer(clientX, clientY, rect, viewportWidth, viewportHeight) {
    const width = rect && Number.isFinite(rect.width) ? rect.width : 0;
    const height = rect && Number.isFinite(rect.height) ? rect.height : 0;
    const left = rect && Number.isFinite(rect.left) ? rect.left : 0;
    const top = rect && Number.isFinite(rect.top) ? rect.top : 0;
    const centerX = left + width / 2;
    const centerY = top + height / 2;
    const viewW = Number.isFinite(viewportWidth) && viewportWidth > 0 ? viewportWidth : 0;
    const viewH = Number.isFinite(viewportHeight) && viewportHeight > 0 ? viewportHeight : 0;
    const pointerX = Number(clientX);
    const pointerY = Number(clientY);
    const dx = Number.isFinite(pointerX) ? pointerX - centerX : 0;
    const dy = Number.isFinite(pointerY) ? pointerY - centerY : 0;
    const maxX = Math.max(0, viewW - 1);
    const maxY = Math.max(0, viewH - 1);
    const rightSpan = viewW > 0 ? Math.max(1, maxX - centerX) : LOOK_MIN_X;
    const leftSpan = viewW > 0 ? Math.max(1, centerX) : LOOK_MIN_X;
    const upSpan = viewH > 0 ? Math.max(1, centerY) : LOOK_MIN_Y;
    const downSpan = viewH > 0 ? Math.max(1, maxY - centerY) : LOOK_MIN_Y;
    return {
      x: amplifyPointerRatio(clamp(dx / (dx >= 0 ? rightSpan : leftSpan), -1, 1)),
      y: amplifyPointerRatio(clamp(-dy / (-dy >= 0 ? upSpan : downSpan), -1, 1)),
    };
  }

  // Translate a drag delta in screen pixels into a look vector. Dragging right
  // looks right; dragging up looks up.
  function dragToLook(dx, dy) {
    return {
      x: clamp(dx / DRAG_TURN_X, -1, 1),
      y: clamp(-dy / DRAG_TURN_Y, -1, 1),
    };
  }

  // Convert a normalized look vector into constrained Euler angles in degrees.
  function poseForLook(look) {
    const value = clampLook(look);
    return {
      yaw: value.x * POSE_LIMITS.yaw,
      pitch: value.y * POSE_LIMITS.pitch,
      roll: value.x * POSE_LIMITS.roll,
    };
  }

  // Clamp a combined tracking plus expression pose to the portrait envelope.
  function clampPose(pose) {
    const source = pose || {};
    return {
      yaw: clamp(source.yaw, -POSE_LIMITS.yaw, POSE_LIMITS.yaw),
      pitch: clamp(source.pitch, -POSE_LIMITS.pitch, POSE_LIMITS.pitch),
      roll: clamp(source.roll, -POSE_MAX_ROLL, POSE_MAX_ROLL),
    };
  }

  function easeInOut(t) {
    return t * t * (3 - 2 * t);
  }

  // Smooth rise, short hold and softer release that reaches exactly zero at the
  // end so a reaction always settles without a visible snap.
  function expressionEnvelope(progress) {
    if (!(progress > 0) || progress >= 1) return 0;
    const rise = 0.2;
    const holdEnd = 0.55;
    if (progress < rise) return easeInOut(progress / rise);
    if (progress < holdEnd) return 1;
    return 1 - easeInOut((progress - holdEnd) / (1 - holdEnd));
  }

  // Pure expression sampler used by the controller and by isolated tests. It
  // returns additive pose offsets and eye parameters in the 0..1 eye space.
  // progress is normalized time (0..1) over the expression duration.
  function sampleExpression(kind, progress, options) {
    const pose = { yaw: 0, pitch: 0, roll: 0 };
    const eye = { blink: 0, squint: 0, winkLeft: 0, winkRight: 0, dilation: 0 };
    if (!(progress > 0) || progress >= 1) return { pose, eye };
    const settings = options || {};
    const side = settings.side < 0 ? -1 : 1;

    if (kind === 'slowBlink') {
      // Gentle cosine-shaped close and reopen for an occasional slow idle blink.
      const wave = Math.sin(Math.PI * progress);
      eye.blink = wave * wave;
      return { pose, eye };
    }

    const amount = expressionEnvelope(progress);
    if (kind === 'squint') {
      eye.squint = amount;
      pose.pitch = -EXPRESSION_NOD_PITCH * amount;
    } else if (kind === 'curious') {
      pose.roll = POSE_MAX_ROLL * side * amount;
      pose.pitch = 1.2 * amount;
      eye.dilation = 0.75 * amount;
    } else if (kind === 'wink') {
      const isLeft = settings.eyeSide === 'left';
      if (isLeft) eye.winkLeft = amount;
      else eye.winkRight = amount;
      pose.roll = (isLeft ? -1 : 1) * EXPRESSION_WINK_ROLL * amount;
      pose.pitch = 1.2 * amount;
    }
    return { pose, eye };
  }

  function make(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function translateKey(key) {
    return typeof t === 'function' ? t(key) : key;
  }

  function now() {
    return typeof performance !== 'undefined' && performance && typeof performance.now === 'function'
      ? performance.now()
      : Date.now();
  }

  function spawnBubble(host, index) {
    const old = host.querySelectorAll('.mascotBubble');
    old.forEach((node) => node.remove());
    const bubble = make('span', 'mascotBubble', translateKey(LINES[index % LINES.length]));
    bubble.setAttribute('aria-hidden', 'true');
    host.append(bubble);
    setTimeout(() => bubble.remove(), BUBBLE_MS);
  }

  function spawnParticles(host, x, y) {
    for (let i = 0; i < GLYPHS.length; i += 1) {
      const angle = (-120 + i * 60 + (Math.random() * 20 - 10)) * (Math.PI / 180);
      const distance = 34 + Math.random() * 24;
      const particle = make('span', 'mascot-particle', GLYPHS[i]);
      particle.setAttribute('aria-hidden', 'true');
      particle.style.setProperty('--x', `${x}px`);
      particle.style.setProperty('--y', `${y}px`);
      particle.style.setProperty('--dx', `${Math.cos(angle) * distance}px`);
      particle.style.setProperty('--dy', `${Math.sin(angle) * distance - 10}px`);
      particle.style.setProperty('--rot', `${(Math.random() * 60 - 30).toFixed(0)}deg`);
      particle.style.setProperty('--c', COLORS[i % COLORS.length]);
      particle.style.animationDelay = `${i * 35}ms`;
      host.append(particle);
      setTimeout(() => particle.remove(), PARTICLE_MS + i * 35);
    }
  }

  function initMascot() {
    const host = document.getElementById('heroMascot');
    if (!host || host.dataset.mascotBound) return;
    host.dataset.mascotBound = 'true';
    host.innerHTML = MASCOT_MARKUP;
    const canvas = host.querySelector('.mascotCanvas');
    const task =
      typeof document.getElementById === 'function' ? document.getElementById(TASK_ELEMENT_ID) : null;
    host.classList.add('is-fallback');

    const reduceQuery =
      typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-reduced-motion: reduce)')
        : null;
    const requestFrameFn =
      typeof requestAnimationFrame === 'function'
        ? requestAnimationFrame
        : (callback) => setTimeout(() => callback(now()), 16);
    const cancelFrameFn =
      typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : (id) => clearTimeout(id);

    // Check 2D canvas support up front; without it the static photo remains.
    let view = null;
    let bake = null;
    if (
      Portrait &&
      typeof Portrait.renderPortrait === 'function' &&
      Eyes &&
      typeof Eyes.drawEyes === 'function' &&
      canvas &&
      typeof canvas.getContext === 'function'
    ) {
      let context = null;
      let bakeCanvas = null;
      let bakeContext = null;
      try {
        context = canvas.getContext('2d');
        bakeCanvas = document.createElement('canvas');
        bakeCanvas.width = BAKE_SIZE;
        bakeCanvas.height = BAKE_SIZE;
        bakeContext = bakeCanvas.getContext('2d', { willReadFrequently: true });
      } catch (error) {
        context = null;
        bakeContext = null;
      }
      if (
        context &&
        bakeContext &&
        typeof context.createImageData === 'function' &&
        typeof context.putImageData === 'function' &&
        typeof bakeContext.getImageData === 'function'
      ) {
        canvas.width = RENDER_SIZE;
        canvas.height = RENDER_SIZE;
        view = { canvas, context };
        bake = { canvas: bakeCanvas, context: bakeContext };
      }
    }

    let reducedMotion = !!(reduceQuery && reduceQuery.matches);
    let suspended = false;
    let intersecting = true;
    let has3D = false;
    let photo = null;
    let furPatches = null;
    // One stable texture object per controller keeps the portrait renderer's
    // framing cache keyed on texture.data valid across frames; only pixels
    // are refreshed with .set() after the first baked frame initializes it.
    let portraitTexture = null;
    let frameId = null;
    let lastFrameTime = 0;
    let blinkTimer = null;
    let blinkStart = -1;
    let blink = 0;
    let blinkDuration = BLINK_DURATION_MS;
    let blinkSlow = false;
    let activeExpression = null;
    let eyeExpression = { squint: 0, winkLeft: 0, winkRight: 0, dilation: 0 };
    let curiousCount = 0;
    let winkCount = 0;
    let targetLook = { x: 0, y: 0 };
    let gaze = { x: 0, y: 0 };
    let pose = { yaw: 0, pitch: 0, roll: 0 };
    let drag = null;
    let reaction = 0;
    let happyTimer = null;
    let lastDrawnKey = '';
    let lastPointer = null;
    // True only while a pointer is actively driving the gaze. Remembering a
    // pointer position is not enough: typing idle keeps the caret in charge.
    let pointerActive = false;
    let typingActive = false;
    let composing = false;
    let typingTimer = null;
    let taskFrameId = null;

    function drawFrame(force) {
      if (!view || !bake || !photo || suspended) return false;
      const key = [
        pose.yaw.toFixed(3),
        pose.pitch.toFixed(3),
        pose.roll.toFixed(3),
        gaze.x.toFixed(3),
        gaze.y.toFixed(3),
        blink.toFixed(3),
        eyeExpression.squint.toFixed(3),
        eyeExpression.winkLeft.toFixed(3),
        eyeExpression.winkRight.toFixed(3),
        eyeExpression.dilation.toFixed(3),
      ].join(',');
      if (!force && key === lastDrawnKey) return true;
      try {
        const painted = Eyes.drawEyes(bake.context, photo, {
          gaze,
          blink,
          squint: eyeExpression.squint,
          winkLeft: eyeExpression.winkLeft,
          winkRight: eyeExpression.winkRight,
          dilation: eyeExpression.dilation,
          furPatches,
        });
        if (!painted) return false;
        const baked = bake.context.getImageData(0, 0, BAKE_SIZE, BAKE_SIZE);
        if (!portraitTexture) {
          portraitTexture = {
            width: baked.width,
            height: baked.height,
            data: new Uint8ClampedArray(baked.data),
          };
        } else {
          portraitTexture.width = baked.width;
          portraitTexture.height = baked.height;
          portraitTexture.data.set(baked.data);
        }
        const result = Portrait.renderPortrait({
          texture: portraitTexture,
          size: RENDER_SIZE,
          pose: { yaw: pose.yaw, pitch: pose.pitch, roll: pose.roll },
        });
        if (
          !result ||
          !result.data ||
          result.width !== RENDER_SIZE ||
          result.height !== RENDER_SIZE
        ) {
          return false;
        }
        const frame = view.context.createImageData(result.width, result.height);
        frame.data.set(result.data);
        view.context.clearRect(0, 0, result.width, result.height);
        view.context.putImageData(frame, 0, 0);
        lastDrawnKey = key;
        return true;
      } catch (error) {
        return false;
      }
    }

    function clearBlinkTimer() {
      if (blinkTimer !== null) clearTimeout(blinkTimer);
      blinkTimer = null;
    }

    function cancelScheduledFrame() {
      if (frameId !== null) cancelFrameFn(frameId);
      frameId = null;
      lastFrameTime = 0;
    }

    function cancelTaskFrame() {
      if (taskFrameId !== null) cancelFrameFn(taskFrameId);
      taskFrameId = null;
    }

    // Read the live textarea caret through the local task-gaze helper. Null
    // means there is no visible task, so callers use the existing neutral look.
    function measureTaskLook() {
      if (!task || !TaskGaze || typeof TaskGaze.measureTaskLook !== 'function') return null;
      try {
        const look = TaskGaze.measureTaskLook(task, document, host);
        if (!look || !Number.isFinite(look.x) || !Number.isFinite(look.y)) return null;
        return clampLook(look);
      } catch (error) {
        return null;
      }
    }

    function snapToLook(look) {
      targetLook = clampLook(look);
      gaze = { x: targetLook.x, y: targetLook.y };
      pose = poseForLook(targetLook);
    }

    // Apply the current task direction. Snapping is used for the first visible
    // frame, resume and reduced-motion static poses; otherwise the existing
    // eased head follow animates toward the new target.
    function syncTaskTarget(snap) {
      const look = measureTaskLook() || { x: 0, y: 0 };
      if (!snap) {
        setTargetLook(look);
        return;
      }
      snapToLook(look);
      if (has3D && !suspended) drawFrame(true);
    }

    // Typing, caret movement and active IME composition always take priority
    // over the page pointer. Only an explicitly activated pointer may drive
    // the gaze, so a remembered stationary position never takes over on idle.
    function shouldFollowPointer() {
      return (
        !reducedMotion &&
        !typingActive &&
        !composing &&
        pointerActive &&
        lastPointer !== null
      );
    }

    function clearPointer() {
      lastPointer = null;
      pointerActive = false;
    }

    // Stop pointer-driven gaze without discarding the last known position;
    // used when attention returns to the caret (input, scroll, selection) so
    // sub-threshold jitter around a resting mouse cannot steal it back.
    function deactivatePointer() {
      pointerActive = false;
    }

    function cancelTypingIdle() {
      if (typingTimer !== null) clearTimeout(typingTimer);
      typingTimer = null;
    }

    // Coalesce input, selection, IME, scroll and resize measurements into one
    // animation frame without starting a persistent loop.
    function scheduleTaskLook() {
      if (suspended || taskFrameId !== null) return;
      taskFrameId = requestFrameFn(() => {
        taskFrameId = null;
        if (suspended || drag || shouldFollowPointer()) return;
        syncTaskTarget(false);
      });
    }

    function applyPointerLook() {
      if (!shouldFollowPointer() || drag || suspended) return false;
      const rect = host.getBoundingClientRect();
      if (!rect || !rect.width || !rect.height) return false;
      setTargetLook(
        normalizePointer(lastPointer.x, lastPointer.y, rect, window.innerWidth, window.innerHeight),
      );
      return true;
    }

    // Once typing settles the caret remains the source of truth. Any pointer
    // position remembered before or during typing stays only as a movement
    // baseline; the mouse resumes only after a new deliberate movement.
    function onTypingIdle() {
      typingTimer = null;
      if (composing) return;
      typingActive = false;
    }

    function scheduleTypingIdle() {
      cancelTypingIdle();
      if (composing || reducedMotion || suspended) return;
      typingTimer = setTimeout(onTypingIdle, TYPING_IDLE_MS);
    }

    function neutralState() {
      targetLook = { x: 0, y: 0 };
      gaze = { x: 0, y: 0 };
      pose = { yaw: 0, pitch: 0, roll: 0 };
      blink = 0;
      blinkStart = -1;
      blinkDuration = BLINK_DURATION_MS;
      blinkSlow = false;
      activeExpression = null;
      eyeExpression = { squint: 0, winkLeft: 0, winkRight: 0, dilation: 0 };
    }

    function scheduleBlink() {
      clearBlinkTimer();
      if (!has3D || suspended || reducedMotion) return;
      const delay = BLINK_MIN_MS + Math.random() * BLINK_SPREAD_MS;
      blinkTimer = setTimeout(() => {
        blinkTimer = null;
        if (!has3D || suspended || reducedMotion || blinkStart >= 0) return;
        // Defer an idle blink while a click reaction owns the eyes.
        if (activeExpression) {
          scheduleBlink();
          return;
        }
        blinkSlow = Math.random() < SLOW_BLINK_CHANCE;
        blinkDuration = blinkSlow ? EXPRESSION_DURATIONS.slowBlink : BLINK_DURATION_MS;
        blinkStart = now();
        requestFrame();
      }, delay);
    }

    // Reactions never stack: a new click while one is active is ignored for
    // the face (the bubble and particles still acknowledge the petting).
    function startExpression(step) {
      if (!has3D || suspended || reducedMotion || activeExpression) return;
      clearBlinkTimer();
      blinkStart = -1;
      blink = 0;
      blinkSlow = false;
      blinkDuration = BLINK_DURATION_MS;
      const kind = EXPRESSION_CYCLE[step % EXPRESSION_CYCLE.length];
      const options = {};
      if (kind === 'curious') {
        options.side = curiousCount % 2 === 0 ? 1 : -1;
        curiousCount += 1;
      } else if (kind === 'wink') {
        options.eyeSide = winkCount % 2 === 0 ? 'right' : 'left';
        winkCount += 1;
      }
      activeExpression = {
        kind,
        start: now(),
        duration: EXPRESSION_DURATIONS[kind],
        options,
      };
      requestFrame();
    }

    // First successful render swaps the static photo for the portrait canvas.
    // Even an empty task points the first visible frame toward its placeholder.
    function activate() {
      if (has3D || !photo || suspended) return false;
      const initialLook = measureTaskLook();
      if (initialLook) snapToLook(initialLook);
      if (!drawFrame(true)) return false;
      has3D = true;
      host.classList.remove('is-fallback');
      host.classList.add('has-3d');
      scheduleBlink();
      if (targetLook.x !== 0 || targetLook.y !== 0) requestFrame();
      return true;
    }

    function tick(frameTime) {
      frameId = null;
      if (!has3D || suspended) {
        lastFrameTime = 0;
        return;
      }
      const dt = lastFrameTime
        ? Math.min(0.05, Math.max(0.001, (frameTime - lastFrameTime) / 1000))
        : 1 / 60;
      lastFrameTime = frameTime;

      // Pupils react on the first frame; the head eases toward the same look.
      // Reduced motion keeps the same input-directed target without easing.
      gaze = { x: targetLook.x, y: targetLook.y };

      // Advance the active reaction. Once progress reaches 1 the expression is
      // cleared so the pose eases back to the tracking target and frames stop.
      let expression = null;
      if (activeExpression) {
        const progress = (frameTime - activeExpression.start) / activeExpression.duration;
        if (!(progress < 1)) {
          activeExpression = null;
        } else if (!reducedMotion) {
          expression = sampleExpression(
            activeExpression.kind,
            Math.max(0, progress),
            activeExpression.options,
          );
        }
      }
      eyeExpression = expression
        ? {
            squint: expression.eye.squint,
            winkLeft: expression.eye.winkLeft,
            winkRight: expression.eye.winkRight,
            dilation: expression.eye.dilation,
          }
        : { squint: 0, winkLeft: 0, winkRight: 0, dilation: 0 };

      const lookPose = poseForLook(targetLook);
      const targetPose = expression
        ? clampPose({
            yaw: lookPose.yaw + expression.pose.yaw,
            pitch: lookPose.pitch + expression.pose.pitch,
            roll: lookPose.roll + expression.pose.roll,
          })
        : lookPose;
      const factor = reducedMotion ? 1 : 1 - Math.exp(-dt * HEAD_FOLLOW_RATE);
      pose = {
        yaw: pose.yaw + (targetPose.yaw - pose.yaw) * factor,
        pitch: pose.pitch + (targetPose.pitch - pose.pitch) * factor,
        roll: pose.roll + (targetPose.roll - pose.roll) * factor,
      };
      const error = Math.max(
        Math.abs(targetPose.yaw - pose.yaw),
        Math.abs(targetPose.pitch - pose.pitch),
        Math.abs(targetPose.roll - pose.roll),
      );
      const settled = error < POSE_EPSILON;
      if (settled) pose = targetPose;

      let blinking = false;
      if (blinkStart >= 0) {
        const elapsed = frameTime - blinkStart;
        if (elapsed >= blinkDuration) {
          blink = 0;
          blinkStart = -1;
          blinkSlow = false;
          blinkDuration = BLINK_DURATION_MS;
          scheduleBlink();
        } else {
          const progress = Math.max(0, elapsed / blinkDuration);
          blink = blinkSlow
            ? sampleExpression('slowBlink', progress).eye.blink
            : Eyes.blinkAmount(progress);
          blinking = true;
        }
      }

      drawFrame(false);
      if (!settled || blinking || activeExpression) {
        frameId = requestFrameFn(tick);
      } else {
        lastFrameTime = 0;
      }
    }

    function requestFrame() {
      if (!has3D || suspended || frameId !== null) return;
      frameId = requestFrameFn(tick);
    }

    function setTargetLook(look) {
      const next = clampLook(look);
      if (
        Math.abs(next.x - targetLook.x) < LOOK_EPSILON &&
        Math.abs(next.y - targetLook.y) < LOOK_EPSILON
      ) {
        return;
      }
      targetLook = next;
      requestFrame();
    }

    function resetFollow() {
      clearPointer();
      cancelTypingIdle();
      typingActive = false;
      if (drag) return;
      cancelTaskFrame();
      syncTaskTarget(false);
    }

    // Remember an intentional mouse/pen position. Movement below the
    // threshold is treated as stationary jitter and ignored entirely. While
    // typing or composing the position only updates the baseline without
    // changing the caret-directed target; after input ends it never resumes
    // gaze on its own. Outside input, a new deliberate movement activates
    // pointer tracking and keeps following until the next input or cleanup.
    function trackPointerLocation(clientX, clientY, requireMovement) {
      if (reducedMotion) return false;
      const x = Number(clientX);
      const y = Number(clientY);
      if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
      if (
        requireMovement &&
        lastPointer &&
        Math.hypot(x - lastPointer.x, y - lastPointer.y) < POINTER_MOVE_THRESHOLD
      ) {
        return false;
      }
      const rect = host.getBoundingClientRect();
      if (!rect || !rect.width || !rect.height) return false;
      lastPointer = { x, y };
      if (typingActive || composing) {
        pointerActive = false;
        return false;
      }
      pointerActive = true;
      applyPointerLook();
      return true;
    }

    function poke(event) {
      const rect = host.getBoundingClientRect();
      const hasPoint = event && Number.isFinite(event.clientX) && event.clientX > 0;
      const x = hasPoint ? event.clientX - rect.left : rect.width * 0.45;
      const y = hasPoint && Number.isFinite(event.clientY) ? event.clientY - rect.top : rect.height * 0.4;
      host.classList.remove('is-poked');
      void host.offsetWidth;
      host.classList.add('is-poked');
      const step = reaction;
      spawnBubble(host, reaction);
      spawnParticles(host, x, y);
      reaction += 1;
      startExpression(step);
      clearTimeout(happyTimer);
      happyTimer = setTimeout(() => host.classList.remove('is-poked'), HAPPY_MS);
    }

    function onPointerDown(event) {
      if (event.button !== undefined && event.button !== 0) return;
      clearTimeout(happyTimer);
      host.classList.remove('is-poked');
      clearPointer();
      cancelTypingIdle();
      typingActive = false;
      cancelTaskFrame();
      host.setPointerCapture?.(event.pointerId);
      drag = {
        id: event.pointerId,
        startX: event.clientX,
        startY: event.clientY,
        baseX: targetLook.x,
        baseY: targetLook.y,
        moved: false,
      };
      host.classList.add('is-dragging');
      event.preventDefault();
    }

    function onPointerMove(event) {
      if (!drag || event.pointerId !== drag.id) return;
      const dx = event.clientX - drag.startX;
      const dy = event.clientY - drag.startY;
      if (Math.hypot(dx, dy) > DRAG_THRESHOLD) drag.moved = true;
      if (!drag.moved) return;
      if (reducedMotion) return;
      const delta = dragToLook(dx, dy);
      setTargetLook({
        x: drag.baseX + delta.x,
        y: drag.baseY + delta.y,
      });
    }

    function onPointerUp(event) {
      if (!drag || event.pointerId !== drag.id) return;
      const wasClick = !drag.moved;
      drag = null;
      host.releasePointerCapture?.(event.pointerId);
      host.classList.remove('is-dragging');
      if (wasClick) {
        poke(event);
      }
      if (event.pointerType === 'touch' || reducedMotion) {
        resetFollow();
        return;
      }
      if (!trackPointerLocation(event.clientX, event.clientY, false)) resetFollow();
    }

    function onPointerCancel(event) {
      if (!drag || event.pointerId !== drag.id) return;
      drag = null;
      host.classList.remove('is-dragging');
      resetFollow();
    }

    function onKeyDown(event) {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      poke({});
      resetFollow();
    }

    function onWindowPointerMove(event) {
      if (!has3D || reducedMotion || suspended || drag) return;
      if (event.pointerType === 'touch') return;
      trackPointerLocation(event.clientX, event.clientY, true);
    }

    function onWindowBlur() {
      composing = false;
      resetFollow();
    }

    function onTouchEnd(event) {
      if (event.pointerType !== 'touch') return;
      resetFollow();
    }

    function onPointerOut(event) {
      if (!event.relatedTarget) resetFollow();
    }

    function shouldSuspend() {
      return (
        document.hidden ||
        !host.isConnected ||
        !intersecting ||
        (typeof host.getClientRects === 'function' && host.getClientRects().length === 0)
      );
    }

    function syncSuspended() {
      const next = shouldSuspend();
      if (next === suspended) return;
      suspended = next;
      if (suspended) {
        cancelScheduledFrame();
        cancelTaskFrame();
        clearBlinkTimer();
        clearPointer();
        cancelTypingIdle();
        typingActive = false;
        composing = false;
        neutralState();
        return;
      }
      clearPointer();
      cancelTypingIdle();
      typingActive = false;
      composing = false;
      cancelTaskFrame();
      if (!photo) return;
      if (!has3D) {
        activate();
        return;
      }
      // The first frame after returning is already directed at the task.
      syncTaskTarget(true);
      scheduleBlink();
    }

    function onReduceChange(event) {
      reducedMotion = event.matches;
      clearPointer();
      cancelTypingIdle();
      typingActive = false;
      composing = false;
      cancelTaskFrame();
      clearBlinkTimer();
      cancelScheduledFrame();
      neutralState();
      if (reducedMotion) {
        // A fixed input-directed pose replaces easing and blinking.
        if (has3D && !suspended) syncTaskTarget(true);
        return;
      }
      if (has3D && !suspended) {
        syncTaskTarget(true);
        scheduleBlink();
      }
    }

    // Input, focus, selection and scroll events take over from the page
    // pointer at once, then coalesce their mirror measurement. The last
    // pointer position stays as a jitter baseline but no longer drives gaze.
    function focusTaskCaret() {
      typingActive = true;
      pointerActive = false;
      scheduleTypingIdle();
      scheduleTaskLook();
    }

    function onTaskActivity() {
      if (suspended) return;
      focusTaskCaret();
    }

    // Scrolling moves the caret under the viewport; stop pointer tracking at
    // once while keeping the pointer baseline to reject stationary jitter.
    function onTaskScroll() {
      if (suspended) return;
      deactivatePointer();
      focusTaskCaret();
    }

    // The whole IME composition keeps caret priority: no idle timer runs until
    // compositionend, so long compositions never fall back to the pointer.
    function onCompositionStart() {
      if (suspended) return;
      composing = true;
      typingActive = true;
      pointerActive = false;
      cancelTypingIdle();
      scheduleTaskLook();
    }

    function onCompositionUpdate() {
      if (suspended) return;
      composing = true;
      typingActive = true;
      pointerActive = false;
      cancelTypingIdle();
      scheduleTaskLook();
    }

    function onCompositionEnd() {
      if (suspended) return;
      composing = false;
      focusTaskCaret();
    }

    function onSelectionChange() {
      if (suspended || !task) return;
      const active = document.activeElement;
      if (active && active !== task) return;
      onTaskActivity();
    }

    function onResize() {
      if (suspended || drag) return;
      if (shouldFollowPointer()) {
        applyPointerLook();
        return;
      }
      scheduleTaskLook();
    }

    function onWindowFocus() {
      if (suspended || drag) return;
      clearPointer();
      cancelTypingIdle();
      typingActive = false;
      scheduleTaskLook();
    }

    // Load the original photo once, then bake it with dynamic eyes for the
    // anatomical portrait. Any load or render failure keeps the static image.
    if (view && bake && typeof Image === 'function') {
      const image = new Image();
      image.decoding = 'async';
      image.draggable = false;
      image.onload = () => {
        if (!image.naturalWidth && !image.width) return;
        photo = image;
        try {
          furPatches = Eyes.EYES.map((eye) => Eyes.makeFurPatch(image, eye));
        } catch (error) {
          furPatches = [null, null];
        }
        if (!suspended) activate();
      };
      image.onerror = () => {
        photo = null;
        host.classList.add('is-fallback');
      };
      image.src = FALLBACK_IMAGE;
    }

    host.addEventListener('pointerdown', onPointerDown);
    host.addEventListener('pointermove', onPointerMove);
    host.addEventListener('pointerup', onPointerUp);
    host.addEventListener('pointercancel', onPointerCancel);
    host.addEventListener('keydown', onKeyDown);
    host.addEventListener('click', (event) => event.preventDefault());

    if (task) {
      for (const type of TASK_EVENT_TYPES) {
        task.addEventListener(type, onTaskActivity, { passive: true });
      }
      task.addEventListener('compositionstart', onCompositionStart, { passive: true });
      task.addEventListener('compositionupdate', onCompositionUpdate, { passive: true });
      task.addEventListener('compositionend', onCompositionEnd, { passive: true });
      task.addEventListener('scroll', onTaskScroll, { passive: true });
    }

    window.addEventListener('pointermove', onWindowPointerMove, { passive: true });
    window.addEventListener('blur', onWindowBlur);
    window.addEventListener('focus', onWindowFocus);
    window.addEventListener('resize', onResize, { passive: true });
    window.addEventListener('pointerup', onTouchEnd, { passive: true });
    window.addEventListener('pointercancel', onTouchEnd, { passive: true });
    document.addEventListener('selectionchange', onSelectionChange, { passive: true });
    document.addEventListener('pointerout', onPointerOut, { passive: true });
    if (document.documentElement) {
      document.documentElement.addEventListener('pointerleave', resetFollow, { passive: true });
    }

    document.addEventListener('visibilitychange', syncSuspended);
    if (typeof IntersectionObserver === 'function') {
      const observer = new IntersectionObserver((entries) => {
        for (const entry of entries) {
          if (entry.target === host) intersecting = entry.isIntersecting;
        }
        syncSuspended();
      });
      observer.observe(host);
    }

    // Textarea and mascot-host reflow changes the caret or eye positions even
    // when the window itself does not resize.
    if (typeof ResizeObserver === 'function') {
      const resizeObserver = new ResizeObserver(onResize);
      if (task) resizeObserver.observe(task);
      resizeObserver.observe(host);
    }

    if (reduceQuery) {
      if (typeof reduceQuery.addEventListener === 'function') {
        reduceQuery.addEventListener('change', onReduceChange);
      } else if (typeof reduceQuery.addListener === 'function') {
        reduceQuery.addListener(onReduceChange);
      }
    }

    syncSuspended();
    if (has3D && !suspended) scheduleBlink();
  }

  const exported = {
    BAKE_SIZE,
    BLINK_DURATION_MS,
    DRAG_THRESHOLD,
    DRAG_TURN_X,
    DRAG_TURN_Y,
    EXPRESSION_CYCLE,
    EXPRESSION_DURATIONS,
    FALLBACK_IMAGE,
    HEAD_FOLLOW_RATE,
    LOOK_EPSILON,
    LOOK_MIN_X,
    LOOK_MIN_Y,
    MASCOT_MARKUP,
    POINTER_MOVE_THRESHOLD,
    TYPING_IDLE_MS,
    POSE_EPSILON,
    POSE_LIMITS,
    POSE_MAX_ROLL,
    RENDER_SIZE,
    clampPose,
    clampLook,
    dragToLook,
    normalizePointer,
    poseForLook,
    sampleExpression,
  };
  globalThis.NavoMascot = exported;
  if (typeof module !== 'undefined') module.exports = exported;

  if (typeof document === 'undefined') return;
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initMascot, { once: true });
  } else {
    queueMicrotask(initMascot);
  }
})();
