// Caret-to-gaze mapping for the new-task kitten.
// The look target is the signed viewport vector from the kitten's eye midpoint
// to the measured caret line center. The eye midpoint is calibrated from the
// rendered portrait canvas rect and the original photo's average eye UV center,
// which keeps a stable neutral anchor and avoids a gaze feedback loop. The
// horizontal offset blends a smooth tanh response (scaled by 180px) with a
// linear ramp to the visible textarea text span, so nearby carets move clearly
// and far carets still approach full look without saturating after a few
// letters. A caret left of the eyes always looks left, a caret directly below
// looks straight down, and a caret only looks right when it is actually to the
// right. The vertical axis keeps a smooth atan curve. Measurement uses a
// temporary hidden mirror that mirrors textarea wrapping and never stores text.
(function () {
  'use strict';

  // Average of the original 1254px photo eye centers (517,627) and (858,512).
  const EYE_CENTER_UV = Object.freeze({
    x: 687.5 / 1254,
    y: 569.5 / 1254,
  });

  // Horizontal span is the visible text span in CSS pixels (measured as the
  // textarea client width, with the real screenshot span as fallback when no
  // span is supplied). The horizontal mapping blends a fixed 180px tanh term
  // with a linear term that reaches 1 at this span: at a 735px span, offsets of
  // 267, 440 and 600px map to about -0.68, -0.83 and -0.92. Vertical keeps its
  // atan span.
  const LOOK_SPANS = Object.freeze({
    horizontal: 735,
    vertical: 70,
  });

  // Weights and soft scale for the monotone horizontal offset blend.
  const HORIZONTAL_SOFT_SPAN = 180;
  const HORIZONTAL_SOFT_WEIGHT = 0.58;
  const HORIZONTAL_LINEAR_WEIGHT = 0.42;

  // Safe look limits shared with the mascot controller and portrait mesh.
  const LOOK_LIMITS = Object.freeze({
    x: Object.freeze({ min: -1, max: 1 }),
    y: Object.freeze({ min: -1, max: 1 }),
  });

  // Empty task inputs keep pointing left and down toward the placeholder.
  const DEFAULT_TASK_LOOK = Object.freeze({
    x: -1,
    y: -0.95,
  });

  // Styles that affect where a caret lands inside wrapped text. Width is set
  // separately to the textarea's client width so padding and borders match.
  const MIRROR_STYLE_KEYS = Object.freeze([
    'fontFamily',
    'fontSize',
    'fontWeight',
    'fontStyle',
    'fontStretch',
    'fontVariant',
    'fontKerning',
    'fontFeatureSettings',
    'letterSpacing',
    'wordSpacing',
    'lineHeight',
    'textTransform',
    'textIndent',
    'textAlign',
    'textAlignLast',
    'direction',
    'whiteSpace',
    'overflowWrap',
    'wordWrap',
    'wordBreak',
    'hyphens',
    'tabSize',
    'paddingTop',
    'paddingRight',
    'paddingBottom',
    'paddingLeft',
  ]);

  function clamp(value, min, max) {
    if (!Number.isFinite(value)) return 0;
    return Math.max(min, Math.min(max, value));
  }

  function toNumber(value) {
    const parsed = parseFloat(value);
    return Number.isFinite(parsed) ? parsed : 0;
  }

  function validRect(rect) {
    return (
      rect &&
      Number.isFinite(rect.left) &&
      Number.isFinite(rect.top) &&
      Number.isFinite(rect.width) &&
      Number.isFinite(rect.height) &&
      rect.width > 0 &&
      rect.height > 0
    );
  }

  function nodeRect(node, requireSize) {
    if (!node || typeof node.getBoundingClientRect !== 'function') return null;
    try {
      const rect = node.getBoundingClientRect();
      if (!rect || !Number.isFinite(rect.left) || !Number.isFinite(rect.top)) return null;
      if (requireSize && !validRect(rect)) return null;
      return rect;
    } catch (error) {
      return null;
    }
  }

  // Map a signed viewport vector (caret minus eye midpoint) into a look.
  // dx is positive to the right; dyUp is positive upward. Positive y looks up,
  // so a caret below the eyes yields a negative y. The horizontal magnitude is
  // a monotone blend of a tanh response around 180px and a linear ramp clamped
  // at one visible span: odd, zero at dx=0, near +-1 at huge offsets, and still
  // distinct between nearby long-text carets because the linear term follows
  // the whole visible input instead of a fixed short half-distance.
  function taskLookFromCaret(caret, eye, spanWidth) {
    const caretX = caret && Number.isFinite(caret.x) ? caret.x : 0;
    const caretY = caret && Number.isFinite(caret.y) ? caret.y : 0;
    const eyeX = eye && Number.isFinite(eye.x) ? eye.x : 0;
    const eyeY = eye && Number.isFinite(eye.y) ? eye.y : 0;
    const dx = caretX - eyeX;
    const dyUp = eyeY - caretY;
    const horizontalSpan =
      Number.isFinite(spanWidth) && spanWidth > 0 ? spanWidth : LOOK_SPANS.horizontal;
    const distance = Math.abs(dx);
    const horizontal =
      HORIZONTAL_SOFT_WEIGHT * Math.tanh(distance / HORIZONTAL_SOFT_SPAN) +
      HORIZONTAL_LINEAR_WEIGHT * Math.min(1, distance / horizontalSpan);
    const scale = 2 / Math.PI;
    const x = clamp(
      dx < 0 ? -horizontal : horizontal,
      LOOK_LIMITS.x.min,
      LOOK_LIMITS.x.max,
    );
    const y = clamp(
      scale * Math.atan(dyUp / LOOK_SPANS.vertical),
      LOOK_LIMITS.y.min,
      LOOK_LIMITS.y.max,
    );
    return { x, y };
  }

  // Resolve the eye midpoint in viewport CSS pixels. The rendered portrait
  // canvas is inset and scaled by CSS, so its own bounding rect is used. When
  // the canvas is absent (static photo fallback) the host rect fills that role.
  function eyeAnchor(host) {
    if (!host) return null;
    let canvas = null;
    if (typeof host.querySelector === 'function') {
      try {
        canvas = host.querySelector('.mascotCanvas');
      } catch (error) {
        canvas = null;
      }
    }
    const rect = nodeRect(canvas, true) || nodeRect(host, true);
    if (!rect) return null;
    return {
      x: rect.left + EYE_CENTER_UV.x * rect.width,
      y: rect.top + EYE_CENTER_UV.y * rect.height,
    };
  }

  function computedStyles(task, doc) {
    const view =
      (doc && doc.defaultView) || (typeof window !== 'undefined' ? window : null);
    if (view && typeof view.getComputedStyle === 'function') {
      try {
        const styles = view.getComputedStyle(task);
        if (styles) return styles;
      } catch (error) {
        // Fall back to the inline style below.
      }
    }
    return task.style || {};
  }

  function isVisible(task, doc) {
    if (!task || task.hidden) return false;
    if (task.isConnected === false) return false;
    const styles = computedStyles(task, doc);
    if (
      styles &&
      (styles.display === 'none' ||
        styles.visibility === 'hidden' ||
        styles.visibility === 'collapse')
    ) {
      return false;
    }
    if (typeof task.getClientRects === 'function' && task.getClientRects().length === 0) {
      return false;
    }
    if (typeof task.getBoundingClientRect === 'function') {
      const rect = task.getBoundingClientRect();
      if (!rect || !(rect.width > 0 && rect.height > 0)) return false;
    }
    return true;
  }

  // Width of the textarea client box: padding included, scrollbar and borders
  // excluded, matching task.clientWidth.
  function clientWidth(task, styles) {
    if (Number.isFinite(task.clientWidth) && task.clientWidth > 0) return task.clientWidth;
    const rect = nodeRect(task, true);
    if (!rect) return 0;
    const borders =
      toNumber(styles && styles.borderLeftWidth) + toNumber(styles && styles.borderRightWidth);
    return Math.max(1, rect.width - borders);
  }

  function clientHeight(task, styles) {
    if (Number.isFinite(task.clientHeight) && task.clientHeight > 0) return task.clientHeight;
    const rect = nodeRect(task, true);
    if (!rect) return 0;
    const borders =
      toNumber(styles && styles.borderTopWidth) + toNumber(styles && styles.borderBottomWidth);
    return Math.max(1, rect.height - borders);
  }

  function borderOffset(styleValue, fallback) {
    if (typeof styleValue === 'string' && styleValue !== '') {
      const parsed = parseFloat(styleValue);
      if (Number.isFinite(parsed)) return parsed;
    }
    return Number.isFinite(fallback) ? fallback : 0;
  }

  function caretIndex(task, length) {
    const startValue = Number(task.selectionStart);
    const endValue = Number(task.selectionEnd);
    const start = Number.isFinite(startValue)
      ? Math.max(0, Math.min(length, Math.floor(startValue)))
      : length;
    const end = Number.isFinite(endValue)
      ? Math.max(0, Math.min(length, Math.floor(endValue)))
      : start;
    // A backward selection puts the active caret at the start of the range.
    return task.selectionDirection === 'backward' ? start : end;
  }

  function appendText(doc, parent, text) {
    if (!text) return null;
    const node =
      typeof doc.createTextNode === 'function'
        ? doc.createTextNode(text)
        : { nodeType: 3, textContent: text };
    parent.appendChild(node);
    return node;
  }

  function placeCaret(doc, mirror, value, caret) {
    // The zero-width marker keeps offsets and trailing newlines laid out.
    while (mirror.firstChild) mirror.removeChild(mirror.firstChild);
    appendText(doc, mirror, value.slice(0, caret));
    const marker = doc.createElement('span');
    marker.textContent = '\u200b';
    mirror.appendChild(marker);
    appendText(doc, mirror, value.slice(caret));
    return marker;
  }

  function isLineBreak(char) {
    return char === '\n' || char === '\r';
  }

  function hasTrailingLineBreak(value) {
    return value.length > 0 && isLineBreak(value.charAt(value.length - 1));
  }

  function charLengthAt(value, index) {
    const code = value.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff && index + 1 < value.length) {
      const next = value.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) return 2;
    }
    return 1;
  }

  function previousCharStart(value, index) {
    if (index <= 0) return 0;
    const code = value.charCodeAt(index - 1);
    if (code >= 0xdc00 && code <= 0xdfff && index >= 2) {
      const previous = value.charCodeAt(index - 2);
      if (previous >= 0xd800 && previous <= 0xdbff) return index - 2;
    }
    return index - 1;
  }

  function isRangeRect(rect) {
    return (
      rect &&
      Number.isFinite(rect.left) &&
      Number.isFinite(rect.top) &&
      Number.isFinite(rect.width) &&
      Number.isFinite(rect.height) &&
      rect.width >= 0 &&
      rect.height > 0
    );
  }

  // Select a real character range and return its first nonempty client rect.
  function firstRangeRect(owner, node, start, end) {
    try {
      const range = owner.createRange();
      if (
        !range ||
        typeof range.setStart !== 'function' ||
        typeof range.setEnd !== 'function'
      ) {
        return null;
      }
      range.setStart(node, start);
      range.setEnd(node, end);
      if (typeof range.getClientRects === 'function') {
        const rects = range.getClientRects();
        if (rects) {
          for (let index = 0; index < rects.length; index += 1) {
            if (isRangeRect(rects[index])) return rects[index];
          }
        }
      }
      if (typeof range.getBoundingClientRect === 'function') {
        const rect = range.getBoundingClientRect();
        if (isRangeRect(rect)) return rect;
      }
    } catch (error) {
      return null;
    }
    return null;
  }

  function applyMirrorStyles(task, mirror, styles) {
    for (const key of MIRROR_STYLE_KEYS) {
      const value = styles && styles[key];
      if (typeof value === 'string' && value) mirror.style[key] = value;
    }
    // Textareas wrap with pre-wrap and break long unbroken strings even when
    // computed styles are unavailable or report the default normal.
    if (!mirror.style.whiteSpace) mirror.style.whiteSpace = 'pre-wrap';
    if (!mirror.style.overflowWrap || mirror.style.overflowWrap === 'normal') {
      mirror.style.overflowWrap = 'break-word';
    }
    mirror.style.boxSizing = 'border-box';
    mirror.style.position = 'fixed';
    mirror.style.top = '0';
    mirror.style.left = '0';
    mirror.style.margin = '0';
    mirror.style.border = '0';
    mirror.style.height = 'auto';
    mirror.style.minHeight = '0';
    mirror.style.maxHeight = 'none';
    mirror.style.overflow = 'hidden';
    mirror.style.visibility = 'hidden';
    mirror.style.pointerEvents = 'none';
    mirror.style.zIndex = '-1';
    mirror.style.width = Math.max(1, clientWidth(task, styles)) + 'px';
  }

  // Convert a mirror-local caret point to viewport coordinates. Mirror borders
  // do not exist; the textarea's own border offset is added once and its scroll
  // offsets are subtracted once before clamping an offscreen caret to the
  // nearest visible edge of the padding box.
  function caretPointFromLocal(task, localX, localY, styles) {
    const taskRect = nodeRect(task, true);
    if (!taskRect) return null;
    const borderLeft = borderOffset(styles && styles.borderLeftWidth, task.clientLeft);
    const borderTop = borderOffset(styles && styles.borderTopWidth, task.clientTop);
    const scrollLeft = Number.isFinite(task.scrollLeft) ? task.scrollLeft : 0;
    const scrollTop = Number.isFinite(task.scrollTop) ? task.scrollTop : 0;
    const originX = taskRect.left + borderLeft;
    const originY = taskRect.top + borderTop;
    const width = clientWidth(task, styles);
    const height = clientHeight(task, styles);

    const x = clamp(originX + localX - scrollLeft, originX, originX + width);
    const y = clamp(originY + localY - scrollTop, originY, originY + height);
    return { x, y };
  }

  function measureCaretPoint(task, mirror, marker, styles) {
    const mirrorRect = nodeRect(mirror, false) || { left: 0, top: 0, width: 0, height: 0 };
    const markerRect = nodeRect(marker, false);
    const mirrorLeft = Number.isFinite(mirrorRect.left) ? mirrorRect.left : 0;
    const mirrorTop = Number.isFinite(mirrorRect.top) ? mirrorRect.top : 0;
    const markerLeft = markerRect
      ? markerRect.left
      : Number.isFinite(marker.offsetLeft)
        ? marker.offsetLeft
        : 0;
    const markerTop = markerRect
      ? markerRect.top
      : Number.isFinite(marker.offsetTop)
        ? marker.offsetTop
        : 0;
    const markerWidth =
      markerRect && Number.isFinite(markerRect.width) && markerRect.width > 0
        ? markerRect.width
        : 0;
    const lineHeight = toNumber(styles && styles.lineHeight);
    const markerHeight =
      markerRect && Number.isFinite(markerRect.height) && markerRect.height > 0
        ? markerRect.height
        : lineHeight;

    const localX = markerLeft - mirrorLeft + markerWidth / 2;
    const localY = markerTop - mirrorTop + markerHeight / 2;
    return caretPointFromLocal(task, localX, localY, styles);
  }

  // Measure the caret from a real character range inside the unbroken mirror
  // text. The next character's leading edge starts the caret's visual line,
  // which stays correct at soft-wrap boundaries where an inserted zero-width
  // marker would stick to the previous line. At line ends and newlines the
  // previous character's trailing edge is used; a trailing hard newline uses a
  // sentinel laid out on the final empty line.
  function measureRangeCaretPoint(
    owner,
    task,
    mirror,
    textNode,
    sentinelNode,
    value,
    caret,
    styles,
  ) {
    if (!textNode) return null;
    const mirrorRect = nodeRect(mirror, false) || { left: 0, top: 0, width: 0, height: 0 };
    const mirrorLeft = Number.isFinite(mirrorRect.left) ? mirrorRect.left : 0;
    const mirrorTop = Number.isFinite(mirrorRect.top) ? mirrorRect.top : 0;
    const direction = (styles && styles.direction) || mirror.style.direction || '';
    const isRtl = String(direction).toLowerCase() === 'rtl';

    let rect = null;
    let atLeadingEdge = true;
    if (caret < value.length && !isLineBreak(value.charAt(caret))) {
      const end = caret + charLengthAt(value, caret);
      rect = firstRangeRect(owner, textNode, caret, end);
      atLeadingEdge = true;
    } else if (caret > 0 && !isLineBreak(value.charAt(caret - 1))) {
      const start = previousCharStart(value, caret);
      rect = firstRangeRect(owner, textNode, start, caret);
      atLeadingEdge = false;
    } else if (caret === value.length && sentinelNode) {
      rect = firstRangeRect(owner, sentinelNode, 0, 1);
      atLeadingEdge = true;
    }
    if (!rect) return null;

    const rectRight = Number.isFinite(rect.right) ? rect.right : rect.left + rect.width;
    const edgeX = isRtl
      ? atLeadingEdge
        ? rectRight
        : rect.left
      : atLeadingEdge
        ? rect.left
        : rectRight;
    const centerY = rect.top + rect.height / 2;
    return caretPointFromLocal(task, edgeX - mirrorLeft, centerY - mirrorTop, styles);
  }

  function resolveEyeAnchor(host, task, doc) {
    let target = host;
    if (!target && doc && typeof doc.getElementById === 'function') {
      target = doc.getElementById('heroMascot');
    }
    const anchor = eyeAnchor(target);
    if (anchor) return anchor;
    // Last-resort anchor when no mascot host is available: task top-right.
    const rect = nodeRect(task, true);
    if (!rect) return null;
    return { x: rect.left + rect.width, y: rect.top };
  }

  // Measure the active caret line center and return a signed left/down gaze
  // vector, or null when the textarea is not measurable.
  function measureTaskLook(task, doc, host) {
    const owner = doc || (typeof document !== 'undefined' ? document : null);
    if (!owner || !isVisible(task, owner)) return null;
    const styles = computedStyles(task, owner);
    const value = typeof task.value === 'string' ? task.value : '';
    // Empty inputs keep pointing at the placeholder without measuring.
    if (!value) return { ...DEFAULT_TASK_LOOK };

    const eye = resolveEyeAnchor(host, task, owner);
    if (!eye) return null;

    const parent = owner.body || owner.documentElement;
    if (!parent || typeof parent.appendChild !== 'function') return null;

    const mirror = owner.createElement('div');
    if (!mirror || !mirror.style) return null;
    mirror.setAttribute('aria-hidden', 'true');
    mirror.setAttribute('data-navo-task-mirror', 'true');

    try {
      applyMirrorStyles(task, mirror, styles);
      const caret = caretIndex(task, value.length);
      const canRange = typeof owner.createRange === 'function';
      let textNode = null;
      let sentinelNode = null;
      let marker = null;

      if (canRange) {
        // Keep the original continuous text in one node so wrapping matches
        // the textarea. A trailing hard newline only gets a sentinel to lay
        // out its final empty line.
        textNode = appendText(owner, mirror, value);
        if (caret === value.length && hasTrailingLineBreak(value)) {
          sentinelNode = appendText(owner, mirror, '\u200b');
        }
      } else {
        marker = placeCaret(owner, mirror, value, caret);
      }
      parent.appendChild(mirror);

      let point = null;
      if (canRange) {
        point = measureRangeCaretPoint(
          owner,
          task,
          mirror,
          textNode,
          sentinelNode,
          value,
          caret,
          styles,
        );
      }
      if (!point) {
        // DOM without Range support, or a caret with no selectable real
        // character (for example an empty line), uses the marker fallback.
        if (canRange) {
          while (mirror.firstChild) mirror.removeChild(mirror.firstChild);
          marker = placeCaret(owner, mirror, value, caret);
        }
        point = measureCaretPoint(task, mirror, marker, styles);
      }
      if (!point) return null;
      return taskLookFromCaret(point, eye, clientWidth(task, styles));
    } catch (error) {
      return null;
    } finally {
      // Do not retain user text in the DOM after measuring.
      try {
        mirror.textContent = '';
      } catch (error) {
        // Ignore cleanup failures; the mirror is detached below.
      }
      if (typeof mirror.remove === 'function') {
        mirror.remove();
      } else if (mirror.parentNode === parent && typeof parent.removeChild === 'function') {
        parent.removeChild(mirror);
      }
    }
  }

  const exported = {
    DEFAULT_TASK_LOOK,
    EYE_CENTER_UV,
    LOOK_LIMITS,
    LOOK_SPANS,
    MIRROR_STYLE_KEYS,
    caretIndex,
    eyeAnchor,
    isVisible,
    measureTaskLook,
    taskLookFromCaret,
  };
  globalThis.NavoTaskGaze = exported;
  if (typeof module !== 'undefined') module.exports = exported;
})();
