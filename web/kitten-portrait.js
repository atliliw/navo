/*
 * web/kitten-portrait.js
 *
 * Software-rasterized 3D anatomical kitten portrait. It consumes the caller's
 * original RGBA kitten texture (including animated eyes) and returns a
 * transparent-background RGBA image for the requested head pose.
 *
 * Public API (also available as module.exports in CommonJS):
 *   globalThis.NavoPortrait.renderPortrait({
 *     texture: { width, height, data }, // RGBA, typically 1254 x 1254
 *     size: 240,                        // square output edge in pixels
 *     pose: { yaw, pitch, roll }        // degrees, clamped to the limits below
 *   }) -> { width, height, data: Uint8ClampedArray }
 *
 * Conventions:
 *   - Texture/model anchors use texture pixel coordinates: x right, y down.
 *   - Positive yaw turns the face toward the viewer's right.
 *   - Positive pitch lifts the muzzle (positive up).
 *   - Positive roll tilts the crown clockwise on screen.
 *   - Rotations are around the neck pivot and applied yaw, then pitch, then roll.
 *   - Texture colors are sampled directly with bilinear filtering and premultiplied
 *     alpha; there is no lighting tint or other color modification.
 */
(function (root, factory) {
  'use strict';

  const api = factory();

  if (typeof module === 'object' && module && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.NavoPortrait = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : (typeof self !== 'undefined' ? self : this), function () {
  'use strict';

  // ---------------------------------------------------------------------------
  // Public constants and anatomical anchors (texture pixel coordinates).
  // ---------------------------------------------------------------------------
  const TEXTURE_SIZE = 1254;
  const HEAD_CENTER = Object.freeze({ x: 620, y: 525 });
  const HEAD_RADII = Object.freeze({ x: 575, y: 435 });

  const LANDMARKS = Object.freeze({
    leftEye: Object.freeze({ x: 517, y: 627 }),
    rightEye: Object.freeze({ x: 858, y: 512 }),
    nose: Object.freeze({ x: 744, y: 700 }),
    leftEar: Object.freeze({ x: 90, y: 250 }),
    rightEar: Object.freeze({ x: 944, y: 14 }),
    // Ear roots are placed along the tip-to-skull direction so each ear reads
    // as a ridge growing out of the cranium rather than a floating bump.
    leftEarBase: Object.freeze({ x: 232, y: 338 }),
    rightEarBase: Object.freeze({ x: 856, y: 168 })
  });

  // Tracking limits shared with the mascot controller; expressive tilts may
  // use roll up to POSE_MAX_ROLL on top of the tracking envelope.
  const POSE_LIMITS = Object.freeze({ yaw: 25, pitch: 14, roll: 4 });
  const POSE_MAX_ROLL = 7;
  const DEG = Math.PI / 180;

  // Nominal input limits are accepted as-is, but the effective mesh rotation
  // is softened so extreme tracking poses keep the round face shape, full ears
  // and a stable neck instead of collapsing the head onto the paws. Diagonal
  // yaw+pitch poses are softened further because their combined effects stack.
  const EFFECTIVE_ROTATION = Object.freeze({ yaw: 18.5, pitch: 7, roll: 7 });
  const DIAGONAL_SOFTEN = 0.25;

  // Camera and skeleton values are in texture pixel units. Keeping the camera
  // far relative to the head depth avoids wide-angle distortion at the pose
  // limits while still producing true perspective parallax. The pivot sits
  // near the face plane so yaw and pitch orbit the head instead of swinging it
  // sideways and down through the neck.
  const CAMERA_DISTANCE = 2400;
  const NECK_PIVOT = Object.freeze({ x: 0, y: HEAD_CENTER.y - 900, z: 90 });

  // Linear blend skinning: the head is fully bound above y=750, blends out
  // smoothly, and is completely unbound by y=965 so the paws stay stationary.
  const SKIN_START_Y = 750;
  const SKIN_END_Y = 965;

  const MESH_COLUMNS = 112;
  const MESH_ROWS = 112;
  const RENDER_MARGIN = 0.03;
  const DEFAULT_SIZE = 240;
  const MIN_SIZE = 8;
  const MAX_SIZE = 2048;
  const MAX_SUPERSAMPLE = 3;
  const FRAMING_PADDING = 16;

  // Anatomical depth lobes, [cx, cy, sigmaX, sigmaY, amplitude] in texture
  // pixels. All lobes are additive on top of the ellipsoidal cranium dome.
  // Positive amplitudes project toward the viewer; negative amplitudes carve
  // sockets. The asymmetric positions follow the tilted kitten head.
  const VOLUME_LOBES = Object.freeze([
    [660, 430, 185, 115, 18],  // forehead dome
    [525, 535, 115, 42, 10],   // left brow ridge
    [840, 430, 110, 40, 10],   // right brow ridge
    [692, 520, 44, 92, 28],    // upper nose bridge
    [716, 612, 40, 68, 32],    // lower nose bridge
    [744, 700, 40, 34, 40],    // projecting nose pad
    [517, 627, 112, 86, -36],  // left eye socket
    [517, 627, 52, 40, 27],    // left eyeball volume inside the socket
    [858, 512, 102, 80, -34],  // right eye socket
    [858, 512, 50, 38, 25],    // right eyeball volume inside the socket
    [350, 735, 170, 125, 62],  // left cheek
    [995, 650, 150, 118, 58],  // right cheek
    [650, 768, 110, 78, 70],   // left whisker pad
    [862, 702, 96, 72, 64],    // right whisker pad
    [770, 832, 78, 46, 28],    // chin
    [700, 880, 250, 80, 22],   // jaw / upper neck filler
    [380, 1085, 180, 160, 95], // left paw volume
    [820, 1085, 180, 160, 95]  // right paw volume
  ]);

  // Ear ridges, [tipX, tipY, baseX, baseY, amplitude].
  const EAR_RIDGES = Object.freeze([
    [LANDMARKS.leftEar.x, LANDMARKS.leftEar.y, LANDMARKS.leftEarBase.x, LANDMARKS.leftEarBase.y, 86],
    [LANDMARKS.rightEar.x, LANDMARKS.rightEar.y, LANDMARKS.rightEarBase.x, LANDMARKS.rightEarBase.y, 94]
  ]);

  // ---------------------------------------------------------------------------
  // Small numeric helpers.
  // ---------------------------------------------------------------------------
  function clamp(value, min, max) {
    return value < min ? min : (value > max ? max : value);
  }

  function finiteOrZero(value) {
    const number = Number(value);
    return Number.isFinite(number) ? number : 0;
  }

  function normalizeGridCount(value, fallback) {
    const number = Number(value);
    if (!Number.isFinite(number)) {
      return fallback;
    }
    return clamp(Math.round(number), 2, 512);
  }

  // ---------------------------------------------------------------------------
  // Anatomy: a single-valued depth field over the texture plane.
  // ---------------------------------------------------------------------------
  function earRidgeDepth(x, y, tipX, tipY, baseX, baseY, amplitude) {
    const dx = baseX - tipX;
    const dy = baseY - tipY;
    const lengthSq = dx * dx + dy * dy;
    const px = x - tipX;
    const py = y - tipY;

    // Ear-local coordinates: along is 0 at the tip and 1 at the root; across
    // is the perpendicular distance normalized by ear length.
    const along = (px * dx + py * dy) / lengthSq;
    if (along < -0.65 || along > 1.8) {
      return 0;
    }
    const across = Math.abs(px * dy - py * dx) / lengthSq;
    const widened = along < 0 ? 0 : (along > 1 ? 1 : along);

    // The ridge peaks between tip and root and blends into the cranium at the
    // root. It narrows toward the tip to preserve a recognizable ear profile.
    const alongDelta = (along - 0.36) / 0.4;
    const alongWeight = Math.exp(-0.5 * alongDelta * alongDelta);
    const width = 0.2 + 0.34 * widened;
    const acrossDelta = across / width;
    const acrossWeight = Math.exp(-0.5 * acrossDelta * acrossDelta);
    return amplitude * alongWeight * acrossWeight;
  }

  /**
   * Returns the anatomical depth (z toward the camera, in texture pixels) for
   * a texture-space point. The cranium is a domed ellipsoid; ears, cheeks,
   * muzzle pads, nose bridge, nose, eye sockets, eyeballs, chin and paws are
   * smooth volume additions.
   */
  function anatomicalDepth(x, y) {
    const hx = (x - HEAD_CENTER.x) / HEAD_RADII.x;
    const hy = (y - HEAD_CENTER.y) / HEAD_RADII.y;
    const inside = 1 - hx * hx - hy * hy;
    let z = inside > 0 ? 245 * Math.pow(inside, 0.6) : 0;

    for (let i = 0; i < VOLUME_LOBES.length; i++) {
      const lobe = VOLUME_LOBES[i];
      const dx = (x - lobe[0]) / lobe[2];
      const dy = (y - lobe[1]) / lobe[3];
      z += lobe[4] * Math.exp(-0.5 * (dx * dx + dy * dy));
    }
    for (let i = 0; i < EAR_RIDGES.length; i++) {
      const ear = EAR_RIDGES[i];
      z += earRidgeDepth(x, y, ear[0], ear[1], ear[2], ear[3], ear[4]);
    }
    return z;
  }

  /**
   * Linear blend weight in [0, 1]: 1 on the head, smoothly falling to 0 at the
   * stationary paws. Zero for every texture row below y=965.
   */
  function skinWeight(textureY) {
    if (textureY <= SKIN_START_Y) {
      return 1;
    }
    if (textureY >= SKIN_END_Y) {
      return 0;
    }
    const t = (textureY - SKIN_START_Y) / (SKIN_END_Y - SKIN_START_Y);
    return 1 - t * t * (3 - 2 * t);
  }

  // ---------------------------------------------------------------------------
  // Poses and rotation.
  // ---------------------------------------------------------------------------
  function normalizePose(pose) {
    const source = pose || {};
    return {
      yaw: clamp(finiteOrZero(source.yaw), -POSE_LIMITS.yaw, POSE_LIMITS.yaw),
      pitch: clamp(finiteOrZero(source.pitch), -POSE_LIMITS.pitch, POSE_LIMITS.pitch),
      roll: clamp(finiteOrZero(source.roll), -POSE_MAX_ROLL, POSE_MAX_ROLL)
    };
  }

  /**
   * Row-major 3x3 rotation matrix Rz(roll) * Rx(pitch) * Ry(yaw), with angles
   * in degrees. Positive yaw turns right, positive pitch looks up, and
   * positive roll tilts the crown clockwise on screen.
   */
  function rotationMatrix(yawDegrees, pitchDegrees, rollDegrees) {
    const yaw = finiteOrZero(yawDegrees) * DEG;
    const pitch = finiteOrZero(pitchDegrees) * DEG;
    const roll = finiteOrZero(rollDegrees) * DEG;
    const cy = Math.cos(yaw);
    const sy = Math.sin(yaw);
    const cp = Math.cos(pitch);
    const sp = Math.sin(pitch);
    const cr = Math.cos(roll);
    const sr = Math.sin(roll);

    return [
      cr * cy - sr * sp * sy, sr * cp, cr * sy + sr * sp * cy,
      -sr * cy - cr * sp * sy, cr * cp, -sr * sy + cr * sp * cy,
      -cp * sy, -sp, cp * cy
    ];
  }

  /**
   * Maps a clamped input pose to the softened effective mesh rotation. Scales
   * yaw and pitch proportionally to their nominal limits, damps both axes on
   * diagonal poses, and keeps roll within its shared envelope.
   */
  function effectivePose(pose) {
    const normalized = normalizePose(pose);
    const yawRatio = normalized.yaw / POSE_LIMITS.yaw;
    const pitchRatio = normalized.pitch / POSE_LIMITS.pitch;
    const diagonalLoad = Math.abs(yawRatio * pitchRatio);
    const diagonalScale = 1 - DIAGONAL_SOFTEN * diagonalLoad;
    return {
      yaw: yawRatio * EFFECTIVE_ROTATION.yaw * diagonalScale,
      pitch: pitchRatio * EFFECTIVE_ROTATION.pitch * diagonalScale,
      roll: normalized.roll * (EFFECTIVE_ROTATION.roll / POSE_MAX_ROLL)
    };
  }

  /**
   * Rotation matrix for a pose object (or explicit yaw, pitch, roll arguments),
   * clamped to the supported pose limits and softened to the effective mesh
   * rotation. This is the single transform shared by framing, projection and
   * rendering.
   */
  function poseMatrix(poseOrYaw, pitch, roll) {
    const normalized = typeof poseOrYaw === 'number'
      ? normalizePose({ yaw: poseOrYaw, pitch: pitch, roll: roll })
      : normalizePose(poseOrYaw);
    const effective = effectivePose(normalized);
    return rotationMatrix(effective.yaw, effective.pitch, effective.roll);
  }

  // ---------------------------------------------------------------------------
  // Indexed UV mesh.
  // ---------------------------------------------------------------------------
  /**
   * Builds the dense indexed grid mesh in true 3D. Every vertex stores:
   *   - base: inverse-perspective-compensated 3D position (x, y, z),
   *   - uvs: texture-space coordinates (0..TEXTURE_SIZE),
   *   - weights: linear blend skinning weights.
   *
   * Neutral projection identity: for a vertex at texture coordinate (u, v) and
   * depth z, base X/Y are scaled by (CAMERA_DISTANCE - z) / CAMERA_DISTANCE.
   * Projecting that point back through the camera cancels the factor, so at
   * zero pose the mesh lands exactly on the source texture coordinates, while
   * nonzero poses get full perspective and depth-buffer parallax.
   */
  function buildHeadMesh(columns, rows) {
    const cols = normalizeGridCount(columns, MESH_COLUMNS);
    const gridRows = normalizeGridCount(rows, MESH_ROWS);
    const stride = cols + 1;
    const vertexCount = stride * (gridRows + 1);
    const base = new Float32Array(vertexCount * 3);
    const uvs = new Float32Array(vertexCount * 2);
    const weights = new Float32Array(vertexCount);

    let vertex = 0;
    for (let row = 0; row <= gridRows; row++) {
      const y = (row / gridRows) * TEXTURE_SIZE;
      const weight = skinWeight(y);
      for (let col = 0; col <= cols; col++, vertex++) {
        const x = (col / cols) * TEXTURE_SIZE;
        const z = anatomicalDepth(x, y);
        const perspectiveShrink = (CAMERA_DISTANCE - z) / CAMERA_DISTANCE;
        const j = vertex * 3;

        base[j] = (x - HEAD_CENTER.x) * perspectiveShrink;
        base[j + 1] = (HEAD_CENTER.y - y) * perspectiveShrink;
        base[j + 2] = z;
        uvs[vertex * 2] = x;
        uvs[vertex * 2 + 1] = y;
        weights[vertex] = weight;
      }
    }

    const indices = new Uint32Array(cols * gridRows * 6);
    let cursor = 0;
    for (let row = 0; row < gridRows; row++) {
      for (let col = 0; col < cols; col++) {
        const topLeft = row * stride + col;
        const topRight = topLeft + 1;
        const bottomLeft = topLeft + stride;
        const bottomRight = bottomLeft + 1;

        indices[cursor++] = topLeft;
        indices[cursor++] = bottomLeft;
        indices[cursor++] = topRight;
        indices[cursor++] = topRight;
        indices[cursor++] = bottomLeft;
        indices[cursor++] = bottomRight;
      }
    }

    return {
      columns: cols,
      rows: gridRows,
      vertexCount: vertexCount,
      base: base,
      uvs: uvs,
      weights: weights,
      indices: indices,
      textureSize: TEXTURE_SIZE
    };
  }

  let sharedMesh = null;

  function getHeadMesh() {
    if (!sharedMesh) {
      sharedMesh = buildHeadMesh(MESH_COLUMNS, MESH_ROWS);
    }
    return sharedMesh;
  }

  // ---------------------------------------------------------------------------
  // Camera projection and skinning helpers.
  // ---------------------------------------------------------------------------
  /**
   * Projects a 3D model point to neutral-camera texture space. Returned x/y are
   * in texture coordinates (pixels), depth is camera distance, and invW is
   * 1 / depth used for perspective-correct interpolation.
   */
  function projectModelPoint(x, y, z) {
    const depth = CAMERA_DISTANCE - z;
    const invW = 1 / depth;
    return {
      x: HEAD_CENTER.x + CAMERA_DISTANCE * x * invW,
      y: HEAD_CENTER.y - CAMERA_DISTANCE * y * invW,
      depth: depth,
      invW: invW
    };
  }

  /**
   * Applies rotation around the neck pivot and linear blend skinning to a base
   * vertex. `weight` 1 follows the rotated head; weight 0 stays at the base
   * (stationary) position.
   */
  function transformVertex(base, weight, matrix, pivot) {
    const point = Array.isArray(base) ? { x: base[0], y: base[1], z: base[2] } : base;
    const p = pivot || NECK_PIVOT;
    const w = weight == null ? 1 : clamp(finiteOrZero(weight), 0, 1);
    const rx = point.x - p.x;
    const ry = point.y - p.y;
    const rz = point.z - p.z;

    const rotatedX = matrix[0] * rx + matrix[1] * ry + matrix[2] * rz + p.x;
    const rotatedY = matrix[3] * rx + matrix[4] * ry + matrix[5] * rz + p.y;
    const rotatedZ = matrix[6] * rx + matrix[7] * ry + matrix[8] * rz + p.z;

    return {
      x: point.x + (rotatedX - point.x) * w,
      y: point.y + (rotatedY - point.y) * w,
      z: point.z + (rotatedZ - point.z) * w
    };
  }

  // ---------------------------------------------------------------------------
  // Texture validation, framing and sampling.
  // ---------------------------------------------------------------------------
  function validateTexture(texture) {
    if (!texture || typeof texture !== 'object') {
      throw new TypeError('NavoPortrait: texture must be an object with width, height, and RGBA data.');
    }
    const width = Math.floor(Number(texture.width));
    const height = Math.floor(Number(texture.height));
    if (!(width > 0) || !(height > 0)) {
      throw new RangeError('NavoPortrait: texture width and height must be positive.');
    }
    const data = texture.data;
    if (!data || typeof data.length !== 'number') {
      throw new TypeError('NavoPortrait: texture.data must be an RGBA array-like object.');
    }
    if (data.length < width * height * 4) {
      throw new RangeError('NavoPortrait: texture.data must contain width * height * 4 RGBA values.');
    }
    return { width: width, height: height, data: data };
  }

  /**
   * Computes a pose-independent framing transform (normalized output units).
   * The union of projected opaque mesh vertices over the pose envelope is
   * fitted uniformly inside the 3% margin, so the silhouette never clips and
   * never stretches for any supported pose.
   */
  function computeFraming(mesh, texture) {
    const source = validateTexture(texture);
    const data = source.data;
    const tw = source.width;
    const th = source.height;
    const uvs = mesh.uvs;
    const base = mesh.base;
    const weights = mesh.weights;
    const scaleU = tw / TEXTURE_SIZE;
    const scaleV = th / TEXTURE_SIZE;

    // Only vertices sitting on a non-transparent texel define the silhouette
    // envelope. Padding below covers texels between grid vertices.
    const opaque = [];
    for (let i = 0; i < mesh.vertexCount; i++) {
      let ix = Math.floor(uvs[i * 2] * scaleU);
      let iy = Math.floor(uvs[i * 2 + 1] * scaleV);
      ix = ix < 0 ? 0 : (ix >= tw ? tw - 1 : ix);
      iy = iy < 0 ? 0 : (iy >= th ? th - 1 : iy);
      if (data[(iy * tw + ix) * 4 + 3] > 0) {
        opaque.push(i);
      }
    }

    let minX;
    let maxX;
    let minY;
    let maxY;

    if (opaque.length === 0) {
      // Entirely transparent texture: retain a stable square framing.
      minX = 24;
      maxX = 1230;
      minY = -20;
      maxY = 1264;
    } else {
      minX = Infinity;
      maxX = -Infinity;
      minY = Infinity;
      maxY = -Infinity;

      const yawValues = [-POSE_LIMITS.yaw, 0, POSE_LIMITS.yaw];
      const pitchValues = [-POSE_LIMITS.pitch, 0, POSE_LIMITS.pitch];
      const rollValues = [-POSE_MAX_ROLL, 0, POSE_MAX_ROLL];
      const pivotX = NECK_PIVOT.x;
      const pivotY = NECK_PIVOT.y;
      const pivotZ = NECK_PIVOT.z;

      for (let yi = 0; yi < 3; yi++) {
        for (let pi = 0; pi < 3; pi++) {
          for (let ri = 0; ri < 3; ri++) {
            const m = poseMatrix({
              yaw: yawValues[yi],
              pitch: pitchValues[pi],
              roll: rollValues[ri]
            });
            const m0 = m[0], m1 = m[1], m2 = m[2];
            const m3 = m[3], m4 = m[4], m5 = m[5];
            const m6 = m[6], m7 = m[7], m8 = m[8];

            for (let k = 0; k < opaque.length; k++) {
              const i = opaque[k];
              const j = i * 3;
              const bx = base[j];
              const by = base[j + 1];
              const bz = base[j + 2];
              const w = weights[i];
              let X = bx;
              let Y = by;
              let Z = bz;

              if (w > 0) {
                const rx = bx - pivotX;
                const ry = by - pivotY;
                const rz = bz - pivotZ;
                const rX = m0 * rx + m1 * ry + m2 * rz + pivotX;
                const rY = m3 * rx + m4 * ry + m5 * rz + pivotY;
                const rZ = m6 * rx + m7 * ry + m8 * rz + pivotZ;
                X = bx + (rX - bx) * w;
                Y = by + (rY - by) * w;
                Z = bz + (rZ - bz) * w;
              }

              const invW = 1 / (CAMERA_DISTANCE - Z);
              const rawX = HEAD_CENTER.x + CAMERA_DISTANCE * X * invW;
              const rawY = HEAD_CENTER.y - CAMERA_DISTANCE * Y * invW;

              if (rawX < minX) minX = rawX;
              if (rawX > maxX) maxX = rawX;
              if (rawY < minY) minY = rawY;
              if (rawY > maxY) maxY = rawY;
            }
          }
        }
      }
    }

    minX -= FRAMING_PADDING;
    maxX += FRAMING_PADDING;
    minY -= FRAMING_PADDING;
    maxY += FRAMING_PADDING;

    const spanX = maxX - minX;
    const spanY = maxY - minY;
    const usable = 1 - 2 * RENDER_MARGIN;
    const unitScale = usable / Math.max(spanX, spanY);
    const centerX = (minX + maxX) * 0.5;
    const centerY = (minY + maxY) * 0.5;

    return {
      unitScale: unitScale,
      unitOffsetX: 0.5 - unitScale * centerX,
      unitOffsetY: 0.5 - unitScale * centerY,
      minX: minX,
      maxX: maxX,
      minY: minY,
      maxY: maxY
    };
  }

  const hasWeakMap = typeof WeakMap === 'function';
  const framingCache = hasWeakMap ? new WeakMap() : null;
  // Framing depends on the pose envelope, so the cache entry records the limit
  // specification and is invalidated if it ever changes.
  const FRAMING_SPEC = [
    POSE_LIMITS.yaw,
    POSE_LIMITS.pitch,
    POSE_LIMITS.roll,
    POSE_MAX_ROLL,
    EFFECTIVE_ROTATION.yaw,
    EFFECTIVE_ROTATION.pitch,
    EFFECTIVE_ROTATION.roll,
    DIAGONAL_SOFTEN,
    NECK_PIVOT.z
  ].join('/');

  function getFraming(mesh, texture) {
    const key = texture.data;
    const canCache = hasWeakMap && key && (typeof key === 'object' || typeof key === 'function');

    if (canCache) {
      const cached = framingCache.get(key);
      if (
        cached &&
        cached.mesh === mesh &&
        cached.width === texture.width &&
        cached.height === texture.height &&
        cached.spec === FRAMING_SPEC
      ) {
        return cached.framing;
      }
    }

    const framing = computeFraming(mesh, texture);
    if (canCache) {
      framingCache.set(key, {
        mesh: mesh,
        width: texture.width,
        height: texture.height,
        spec: FRAMING_SPEC,
        framing: framing
      });
    }
    return framing;
  }

  /**
   * Bilinear RGBA lookup. u and v are continuous texture pixel coordinates in
   * [0, TEXTURE_SIZE] (the same space as mesh UVs), not normalized 0..1.
   * Returns a straight (non-premultiplied) RGBA array in 0..255 units.
   */
  function sampleTextureBilinear(texture, u, v, out) {
    const source = validateTexture(texture);
    const tw = source.width;
    const th = source.height;
    const data = source.data;
    const result = out || [0, 0, 0, 0];

    let tx = clamp(finiteOrZero(u), 0, TEXTURE_SIZE) * (tw / TEXTURE_SIZE) - 0.5;
    let ty = clamp(finiteOrZero(v), 0, TEXTURE_SIZE) * (th / TEXTURE_SIZE) - 0.5;
    if (tx <= 0) {
      tx = 0;
    } else if (tx >= tw - 1) {
      tx = tw - 1;
    }
    if (ty <= 0) {
      ty = 0;
    } else if (ty >= th - 1) {
      ty = th - 1;
    }

    const x0 = Math.floor(tx);
    const y0 = Math.floor(ty);
    const x1 = x0 + 1 < tw ? x0 + 1 : x0;
    const y1 = y0 + 1 < th ? y0 + 1 : y0;
    const fx = tx - x0;
    const fy = ty - y0;

    const b00 = (1 - fx) * (1 - fy);
    const b10 = fx * (1 - fy);
    const b01 = (1 - fx) * fy;
    const b11 = fx * fy;

    const o00 = (y0 * tw + x0) * 4;
    const o10 = (y0 * tw + x1) * 4;
    const o01 = (y1 * tw + x0) * 4;
    const o11 = (y1 * tw + x1) * 4;

    const a00 = data[o00 + 3] / 255;
    const a10 = data[o10 + 3] / 255;
    const a01 = data[o01 + 3] / 255;
    const a11 = data[o11 + 3] / 255;
    const alpha = b00 * a00 + b10 * a10 + b01 * a01 + b11 * a11;

    if (alpha <= 0) {
      result[0] = 0;
      result[1] = 0;
      result[2] = 0;
      result[3] = 0;
      return result;
    }

    // Interpolate premultiplied texels to avoid dark fringes from arbitrary
    // RGB stored in fully transparent texels.
    result[0] = (b00 * a00 * data[o00] + b10 * a10 * data[o10] + b01 * a01 * data[o01] + b11 * a11 * data[o11]) / alpha;
    result[1] = (b00 * a00 * data[o00 + 1] + b10 * a10 * data[o10 + 1] + b01 * a01 * data[o01 + 1] + b11 * a11 * data[o11 + 1]) / alpha;
    result[2] = (b00 * a00 * data[o00 + 2] + b10 * a10 * data[o10 + 2] + b01 * a01 * data[o01 + 2] + b11 * a11 * data[o11 + 2]) / alpha;
    result[3] = alpha * 255;
    return result;
  }

  // ---------------------------------------------------------------------------
  // Software rasterizer.
  // ---------------------------------------------------------------------------
  let scratch = null;

  function acquireScratch(width, height, vertexCount) {
    if (!scratch || scratch.width !== width || scratch.height !== height) {
      const pixelCount = width * height;
      scratch = {
        width: width,
        height: height,
        depth: new Float32Array(pixelCount),
        color: new Float32Array(pixelCount * 4),
        vertexCount: 0,
        sx: null,
        sy: null,
        iw: null,
        u: null,
        v: null
      };
    }

    scratch.depth.fill(0);
    scratch.color.fill(0);

    if (scratch.vertexCount !== vertexCount) {
      scratch.vertexCount = vertexCount;
      scratch.sx = new Float32Array(vertexCount);
      scratch.sy = new Float32Array(vertexCount);
      scratch.iw = new Float32Array(vertexCount);
      scratch.u = new Float32Array(vertexCount);
      scratch.v = new Float32Array(vertexCount);
    }
    return scratch;
  }

  function projectVertices(mesh, matrix, framing, outWidth, outHeight, target) {
    const base = mesh.base;
    const uvs = mesh.uvs;
    const weights = mesh.weights;
    const sx = target.sx;
    const sy = target.sy;
    const iw = target.iw;
    const uOut = target.u;
    const vOut = target.v;

    const D = CAMERA_DISTANCE;
    const cx = HEAD_CENTER.x;
    const cy = HEAD_CENTER.y;
    const scaleX = framing.unitScale * outWidth;
    const scaleY = framing.unitScale * outHeight;
    const offsetX = framing.unitOffsetX * outWidth;
    const offsetY = framing.unitOffsetY * outHeight;

    const m0 = matrix[0], m1 = matrix[1], m2 = matrix[2];
    const m3 = matrix[3], m4 = matrix[4], m5 = matrix[5];
    const m6 = matrix[6], m7 = matrix[7], m8 = matrix[8];
    const pivotX = NECK_PIVOT.x;
    const pivotY = NECK_PIVOT.y;
    const pivotZ = NECK_PIVOT.z;

    for (let i = 0; i < mesh.vertexCount; i++) {
      const j = i * 3;
      const bx = base[j];
      const by = base[j + 1];
      const bz = base[j + 2];
      const w = weights[i];
      let X = bx;
      let Y = by;
      let Z = bz;

      if (w > 0) {
        const rx = bx - pivotX;
        const ry = by - pivotY;
        const rz = bz - pivotZ;
        const rX = m0 * rx + m1 * ry + m2 * rz + pivotX;
        const rY = m3 * rx + m4 * ry + m5 * rz + pivotY;
        const rZ = m6 * rx + m7 * ry + m8 * rz + pivotZ;
        X = bx + (rX - bx) * w;
        Y = by + (rY - by) * w;
        Z = bz + (rZ - bz) * w;
      }

      const invW = 1 / (D - Z);
      const rawX = cx + D * X * invW;
      const rawY = cy - D * Y * invW;

      sx[i] = offsetX + rawX * scaleX;
      sy[i] = offsetY + rawY * scaleY;
      iw[i] = invW;
      uOut[i] = uvs[i * 2] * invW;
      vOut[i] = uvs[i * 2 + 1] * invW;
    }
  }

  function rasterizeMesh(target, mesh, texture) {
    const sx = target.sx;
    const sy = target.sy;
    const iwArr = target.iw;
    const uArr = target.u;
    const vArr = target.v;
    const depth = target.depth;
    const color = target.color;
    const width = target.width;
    const height = target.height;
    const indices = mesh.indices;

    const tw = texture.width;
    const th = texture.height;
    const tex = texture.data;
    const uScale = tw / TEXTURE_SIZE;
    const vScale = th / TEXTURE_SIZE;
    const maxTexX = tw - 1;
    const maxTexY = th - 1;
    const INV_255 = 1 / 255;
    const INSIDE_EPS = -0.0001;
    const BBOX_EPS = 0.01;

    for (let t = 0; t < indices.length; t += 3) {
      let i0 = indices[t];
      let i1 = indices[t + 1];
      let i2 = indices[t + 2];

      let x0 = sx[i0], y0 = sy[i0];
      let x1 = sx[i1], y1 = sy[i1];
      let x2 = sx[i2], y2 = sy[i2];

      let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
      if (area > -1e-7 && area < 1e-7) {
        continue;
      }
      if (area < 0) {
        let swap = i1;
        i1 = i2;
        i2 = swap;
        swap = x1;
        x1 = x2;
        x2 = swap;
        swap = y1;
        y1 = y2;
        y2 = swap;
        area = -area;
      }

      const minX = x0 < x1 ? (x0 < x2 ? x0 : x2) : (x1 < x2 ? x1 : x2);
      const maxX = x0 > x1 ? (x0 > x2 ? x0 : x2) : (x1 > x2 ? x1 : x2);
      const minY = y0 < y1 ? (y0 < y2 ? y0 : y2) : (y1 < y2 ? y1 : y2);
      const maxY = y0 > y1 ? (y0 > y2 ? y0 : y2) : (y1 > y2 ? y1 : y2);
      if (maxX <= 0 || maxY <= 0 || minX >= width || minY >= height) {
        continue;
      }

      let xStart = Math.ceil(minX - 0.5 - BBOX_EPS);
      let xEnd = Math.floor(maxX - 0.5 + BBOX_EPS);
      let yStart = Math.ceil(minY - 0.5 - BBOX_EPS);
      let yEnd = Math.floor(maxY - 0.5 + BBOX_EPS);
      if (xStart < 0) xStart = 0;
      if (yStart < 0) yStart = 0;
      if (xEnd >= width) xEnd = width - 1;
      if (yEnd >= height) yEnd = height - 1;
      if (xStart > xEnd || yStart > yEnd) {
        continue;
      }

      const invArea = 1 / area;
      const iw0 = iwArr[i0], iw1 = iwArr[i1], iw2 = iwArr[i2];
      const u0 = uArr[i0], u1 = uArr[i1], u2 = uArr[i2];
      const v0 = vArr[i0], v1 = vArr[i1], v2 = vArr[i2];

      // Edge functions are linear in screen x/y:
      // w0 = (p1 - p) x (p2 - p), and similarly for the other two edges.
      const a0 = y1 - y2, b0 = x2 - x1, c0 = x1 * y2 - y1 * x2;
      const a1 = y2 - y0, b1 = x0 - x2, c1 = x2 * y0 - y2 * x0;
      const a2 = y0 - y1, b2 = x1 - x0, c2 = x0 * y1 - y0 * x1;
      const startX = xStart + 0.5;

      for (let py = yStart; py <= yEnd; py++) {
        const centerY = py + 0.5;
        let w0 = c0 + a0 * startX + b0 * centerY;
        let w1 = c1 + a1 * startX + b1 * centerY;
        let w2 = c2 + a2 * startX + b2 * centerY;

        for (let px = xStart; px <= xEnd; px++) {
          if (w0 >= INSIDE_EPS && w1 >= INSIDE_EPS && w2 >= INSIDE_EPS) {
            const invW = (w0 * iw0 + w1 * iw1 + w2 * iw2) * invArea;
            const pixelIndex = py * width + px;

            if (invW > depth[pixelIndex]) {
              const inv = 1 / invW;
              const attrScale = invArea * inv;
              const u = (w0 * u0 + w1 * u1 + w2 * u2) * attrScale;
              const v = (w0 * v0 + w1 * v1 + w2 * v2) * attrScale;

              let tx = u * uScale - 0.5;
              let ty = v * vScale - 0.5;
              let ix0, ix1, fx;
              let iy0, iy1, fy;

              if (tx <= 0) {
                ix0 = 0;
                ix1 = 0;
                fx = 0;
              } else if (tx >= maxTexX) {
                ix0 = maxTexX;
                ix1 = maxTexX;
                fx = 0;
              } else {
                ix0 = tx | 0;
                ix1 = ix0 + 1;
                fx = tx - ix0;
              }

              if (ty <= 0) {
                iy0 = 0;
                iy1 = 0;
                fy = 0;
              } else if (ty >= maxTexY) {
                iy0 = maxTexY;
                iy1 = maxTexY;
                fy = 0;
              } else {
                iy0 = ty | 0;
                iy1 = iy0 + 1;
                fy = ty - iy0;
              }

              const row0 = iy0 * tw;
              const row1 = iy1 * tw;
              const o00 = (row0 + ix0) * 4;
              const o10 = (row0 + ix1) * 4;
              const o01 = (row1 + ix0) * 4;
              const o11 = (row1 + ix1) * 4;

              const b00 = (1 - fx) * (1 - fy);
              const b10 = fx * (1 - fy);
              const b01 = (1 - fx) * fy;
              const b11 = fx * fy;

              const a00 = tex[o00 + 3] * INV_255;
              const a10 = tex[o10 + 3] * INV_255;
              const a01 = tex[o01 + 3] * INV_255;
              const a11 = tex[o11 + 3] * INV_255;
              const alpha = b00 * a00 + b10 * a10 + b01 * a01 + b11 * a11;

              if (alpha > 0) {
                const c = pixelIndex * 4;
                color[c] = b00 * a00 * tex[o00] + b10 * a10 * tex[o10] + b01 * a01 * tex[o01] + b11 * a11 * tex[o11];
                color[c + 1] = b00 * a00 * tex[o00 + 1] + b10 * a10 * tex[o10 + 1] + b01 * a01 * tex[o01 + 1] + b11 * a11 * tex[o11 + 1];
                color[c + 2] = b00 * a00 * tex[o00 + 2] + b10 * a10 * tex[o10 + 2] + b01 * a01 * tex[o01 + 2] + b11 * a11 * tex[o11 + 2];
                color[c + 3] = alpha;
                depth[pixelIndex] = invW;
              }
            }
          }
          w0 += a0;
          w1 += a1;
          w2 += a2;
        }
      }
    }
  }

  /**
   * Resolves supersampled premultiplied fragments into straight RGBA output.
   * RGB is weighted by coverage during box filtering and unpremultiplied at
   * the end, leaving transparent pixels exactly zero.
   */
  function resolveOutput(target, side, supersample, out) {
    const width = target.width;
    const color = target.color;

    if (supersample === 1) {
      const count = side * side;
      for (let i = 0; i < count; i++) {
        const c = i * 4;
        const alpha = color[c + 3];
        if (alpha > 0) {
          out[c] = color[c] / alpha;
          out[c + 1] = color[c + 1] / alpha;
          out[c + 2] = color[c + 2] / alpha;
          out[c + 3] = alpha * 255;
        }
      }
      return;
    }

    const samplesPerPixel = supersample * supersample;
    const invSamples = 1 / samplesPerPixel;
    let outputIndex = 0;

    for (let y = 0; y < side; y++) {
      const rowBase = y * supersample * width;
      for (let x = 0; x < side; x++) {
        const blockBase = rowBase + x * supersample;
        let sumR = 0;
        let sumG = 0;
        let sumB = 0;
        let sumA = 0;

        for (let dy = 0; dy < supersample; dy++) {
          let c = (blockBase + dy * width) * 4;
          for (let dx = 0; dx < supersample; dx++, c += 4) {
            sumR += color[c];
            sumG += color[c + 1];
            sumB += color[c + 2];
            sumA += color[c + 3];
          }
        }

        const o = outputIndex * 4;
        outputIndex++;
        if (sumA > 0) {
          out[o] = sumR / sumA;
          out[o + 1] = sumG / sumA;
          out[o + 2] = sumB / sumA;
          out[o + 3] = sumA * invSamples * 255;
        }
      }
    }
  }

  function normalizeSize(size) {
    const number = Number(size);
    if (!Number.isFinite(number)) {
      return DEFAULT_SIZE;
    }
    return clamp(Math.round(number), MIN_SIZE, MAX_SIZE);
  }

  function normalizeSupersample(explicit, side) {
    if (explicit !== undefined && explicit !== null) {
      const number = Number(explicit);
      if (Number.isFinite(number)) {
        return clamp(Math.round(number), 1, MAX_SUPERSAMPLE);
      }
    }
    // 2x supersampling gives clean fur/eye edges at the default portrait size
    // while keeping rendering comfortably real-time in pure JavaScript.
    return side <= 512 ? 2 : 1;
  }

  // ---------------------------------------------------------------------------
  // Public entry point.
  // ---------------------------------------------------------------------------
  /**
   * Renders the kitten portrait for a pose.
   *
   * @param {object} options
   * @param {{width:number,height:number,data:ArrayLike<number>}} options.texture
   *        Original RGBA kitten texture. Its current contents (including
   *        animated eyes) are sampled directly on every call.
   * @param {number} [options.size=240] Square output edge in pixels.
   * @param {{yaw?:number,pitch?:number,roll?:number}} [options.pose]
   *        Degrees; clamped to yaw +/-25, pitch +/-14, roll +/-7.
   * @param {number} [options.supersample] Optional quality override (1..3).
   * @returns {{width:number,height:number,data:Uint8ClampedArray}}
   */
  function renderPortrait(options) {
    if (!options || typeof options !== 'object') {
      throw new TypeError('NavoPortrait.renderPortrait: options object is required.');
    }

    const texture = validateTexture(options.texture);
    const side = normalizeSize(options.size);
    const pose = normalizePose(options.pose);
    const supersample = normalizeSupersample(options.supersample, side);
    const outWidth = side * supersample;
    const outHeight = side * supersample;

    const mesh = getHeadMesh();
    const framing = getFraming(mesh, texture);
    const matrix = poseMatrix(pose);
    const target = acquireScratch(outWidth, outHeight, mesh.vertexCount);

    projectVertices(mesh, matrix, framing, outWidth, outHeight, target);
    rasterizeMesh(target, mesh, texture);

    const data = new Uint8ClampedArray(side * side * 4);
    resolveOutput(target, side, supersample, data);

    return { width: side, height: side, data: data };
  }

  return {
    // Main API
    renderPortrait: renderPortrait,

    // Mesh / anatomy helpers
    buildHeadMesh: buildHeadMesh,
    getHeadMesh: getHeadMesh,
    anatomicalDepth: anatomicalDepth,
    earRidgeDepth: earRidgeDepth,
    skinWeight: skinWeight,

    // Pose, skinning and projection helpers
    normalizePose: normalizePose,
    effectivePose: effectivePose,
    rotationMatrix: rotationMatrix,
    poseMatrix: poseMatrix,
    transformVertex: transformVertex,
    projectModelPoint: projectModelPoint,

    // Texture and framing helpers
    validateTexture: validateTexture,
    sampleTextureBilinear: sampleTextureBilinear,
    computeFraming: computeFraming,

    // Constants
    TEXTURE_SIZE: TEXTURE_SIZE,
    HEAD_CENTER: HEAD_CENTER,
    HEAD_RADII: HEAD_RADII,
    LANDMARKS: LANDMARKS,
    POSE_LIMITS: POSE_LIMITS,
    POSE_MAX_ROLL: POSE_MAX_ROLL,
    EFFECTIVE_ROTATION: EFFECTIVE_ROTATION,
    DIAGONAL_SOFTEN: DIAGONAL_SOFTEN,
    CAMERA_DISTANCE: CAMERA_DISTANCE,
    NECK_PIVOT: NECK_PIVOT,
    SKIN_START_Y: SKIN_START_Y,
    SKIN_END_Y: SKIN_END_Y,
    MESH_COLUMNS: MESH_COLUMNS,
    MESH_ROWS: MESH_ROWS,
    RENDER_MARGIN: RENDER_MARGIN,
    VOLUME_LOBES: VOLUME_LOBES,
    EAR_RIDGES: EAR_RIDGES
  };
});
