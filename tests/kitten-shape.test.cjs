const assert = require('node:assert/strict');
const test = require('node:test');

const portrait = require('../web/kitten-portrait.js');

// Focused shape regression checks for the softened 3D kitten portrait. All
// projections go through the same public skinning, pose-matrix and camera
// helpers the renderer uses.
const mesh = portrait.buildHeadMesh();

function nearestVertex(point) {
  let best = 0;
  let bestDistance = Infinity;
  for (let i = 0; i < mesh.vertexCount; i += 1) {
    const dx = mesh.uvs[i * 2] - point.x;
    const dy = mesh.uvs[i * 2 + 1] - point.y;
    const distance = dx * dx + dy * dy;
    if (distance < bestDistance) {
      bestDistance = distance;
      best = i;
    }
  }
  return best;
}

function project(vertex, pose) {
  const matrix = portrait.poseMatrix(pose);
  const base = [
    mesh.base[vertex * 3],
    mesh.base[vertex * 3 + 1],
    mesh.base[vertex * 3 + 2],
  ];
  const transformed = portrait.transformVertex(base, mesh.weights[vertex], matrix);
  const projected = portrait.projectModelPoint(transformed.x, transformed.y, transformed.z);
  for (const value of [transformed.x, transformed.y, transformed.z]) {
    assert.ok(Number.isFinite(value), 'transformed vertex must be finite');
  }
  for (const value of [projected.x, projected.y, projected.depth]) {
    assert.ok(Number.isFinite(value), 'projected vertex must be finite');
  }
  return { transformed, projected };
}

function distance(a, b) {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

const forehead = nearestVertex({ x: 660, y: 430 });
const chin = nearestVertex({ x: 770, y: 832 });
const leftEye = nearestVertex(portrait.LANDMARKS.leftEye);
const rightEye = nearestVertex(portrait.LANDMARKS.rightEye);
const mouth = nearestVertex({ x: 744, y: 790 });
const nose = nearestVertex(portrait.LANDMARKS.nose);

const extremePoses = [
  { yaw: 25, pitch: 0, roll: 0 },
  { yaw: -25, pitch: 0, roll: 0 },
  { yaw: 0, pitch: 14, roll: 0 },
  { yaw: 0, pitch: -14, roll: 0 },
  { yaw: 0, pitch: 0, roll: 7 },
  { yaw: 0, pitch: 0, roll: -7 },
  { yaw: 25, pitch: 14, roll: 4 },
  { yaw: 25, pitch: -14, roll: 4 },
  { yaw: -25, pitch: 14, roll: -4 },
  { yaw: -25, pitch: -14, roll: -4 },
  { yaw: 25, pitch: -14, roll: -7 },
];

function faceMetrics(pose) {
  const fore = project(forehead, pose).projected;
  const chinPoint = project(chin, pose).projected;
  const eyeMid = {
    x:
      (project(leftEye, pose).projected.x + project(rightEye, pose).projected.x) * 0.5,
    y:
      (project(leftEye, pose).projected.y + project(rightEye, pose).projected.y) * 0.5,
  };
  const mouthPoint = project(mouth, pose).projected;
  return {
    faceHeight: Math.abs(chinPoint.y - fore.y),
    eyeToMouth: distance(eyeMid, mouthPoint),
  };
}

test('effective rotation stays softened and softens diagonals further', () => {
  assert.ok(portrait.POSE_LIMITS.yaw === 25, 'nominal yaw input limit is preserved');
  assert.ok(portrait.POSE_LIMITS.pitch === 14, 'nominal pitch input limit is preserved');
  assert.ok(portrait.EFFECTIVE_ROTATION.yaw <= 19, 'effective yaw is bounded near 18-19 degrees');
  assert.ok(portrait.EFFECTIVE_ROTATION.pitch <= 7.5, 'effective pitch is bounded near 7 degrees');
  assert.ok(portrait.NECK_PIVOT.z >= 70 && portrait.NECK_PIVOT.z <= 120, 'pivot z sits closer to the face');

  const yawAxis = portrait.effectivePose({ yaw: 25, pitch: 0, roll: 0 });
  const pitchAxis = portrait.effectivePose({ yaw: 0, pitch: 14, roll: 0 });
  const diagonal = portrait.effectivePose({ yaw: 25, pitch: 14, roll: 0 });
  assert.ok(diagonal.yaw < yawAxis.yaw, 'diagonal pose softens yaw further');
  assert.ok(diagonal.pitch < pitchAxis.pitch, 'diagonal pose softens pitch further');
});

test('extreme poses preserve projected face height and eye-to-mouth distance', () => {
  const neutral = faceMetrics({ yaw: 0, pitch: 0, roll: 0 });
  assert.ok(neutral.faceHeight > 100, 'neutral face height is substantial');
  assert.ok(neutral.eyeToMouth > 50, 'neutral eye-to-mouth distance is substantial');

  for (const pose of extremePoses) {
    const metrics = faceMetrics(pose);
    const heightRatio = metrics.faceHeight / neutral.faceHeight;
    const mouthRatio = metrics.eyeToMouth / neutral.eyeToMouth;
    assert.ok(
      heightRatio > 0.8 && heightRatio < 1.12,
      `face height ratio ${heightRatio.toFixed(3)} out of bounds at ${JSON.stringify(pose)}`,
    );
    assert.ok(
      mouthRatio > 0.78 && mouthRatio < 1.18,
      `eye-to-mouth ratio ${mouthRatio.toFixed(3)} out of bounds at ${JSON.stringify(pose)}`,
    );
  }
});

test('paws stay stationary for every extreme pose', () => {
  const pawPoses = [
    { yaw: 25, pitch: 14, roll: 7 },
    { yaw: -25, pitch: -14, roll: -7 },
    { yaw: 25, pitch: -14, roll: 4 },
    { yaw: -25, pitch: 14, roll: -4 },
  ];
  let checked = 0;
  for (let i = 0; i < mesh.vertexCount; i += 1) {
    if (mesh.uvs[i * 2 + 1] < portrait.SKIN_END_Y) {
      continue;
    }
    checked += 1;
    assert.equal(mesh.weights[i], 0, 'paw vertices below the blend are unbound');
    const rest = project(i, { yaw: 0, pitch: 0, roll: 0 });
    for (const pose of pawPoses) {
      const posed = project(i, pose);
      assert.deepEqual(posed.transformed, rest.transformed);
      assert.deepEqual(posed.projected, rest.projected);
    }
  }
  assert.ok(checked > 0, 'mesh includes stationary paw vertices');
});

test('nose moves with signed yaw and pitch directions', () => {
  const neutral = project(nose, { yaw: 0, pitch: 0, roll: 0 }).projected;
  const right = project(nose, { yaw: 25, pitch: 0, roll: 0 }).projected;
  const left = project(nose, { yaw: -25, pitch: 0, roll: 0 }).projected;
  const up = project(nose, { yaw: 0, pitch: 14, roll: 0 }).projected;
  const down = project(nose, { yaw: 0, pitch: -14, roll: 0 }).projected;

  assert.ok(right.x > neutral.x + 12, 'positive yaw moves the nose right');
  assert.ok(left.x < neutral.x - 12, 'negative yaw moves the nose left');
  // Texture y grows downward, so positive pitch lifts the muzzle up-screen.
  assert.ok(up.y < neutral.y - 5, 'positive pitch lifts the nose upward');
  assert.ok(down.y > neutral.y + 5, 'negative pitch lowers the nose downward');
});
