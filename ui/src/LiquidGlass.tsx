import React, { useEffect, useLayoutEffect, useRef } from 'react';

/* =========================================================================
   Shared Second-Order Spring Engine (Auto-pauses rAF at 0% idle CPU/GPU)
   ========================================================================= */
class Spring {
  value: number;
  target: number;
  velocity = 0;
  omega: number;
  zeta: number;

  constructor(value: number, omega: number, zeta: number) {
    this.value = value;
    this.target = value;
    this.omega = omega;
    this.zeta = zeta;
  }

  step(dt: number) {
    const w = this.omega;
    const z = this.zeta;
    const accel = -(w * w) * (this.value - this.target) - 2 * z * w * this.velocity;
    this.velocity += accel * dt;
    this.value += this.velocity * dt;
  }

  isSettled(): boolean {
    return Math.abs(this.value - this.target) < 0.0005 && Math.abs(this.velocity) < 0.0005;
  }

  snap() {
    this.value = this.target;
    this.velocity = 0;
  }
}

type AnimatorFn = (dt: number) => boolean;
const activeAnimators = new Set<AnimatorFn>();
let rafId: number | null = null;
let lastTime = 0;

function wakePhysics(fn: AnimatorFn) {
  activeAnimators.add(fn);
  if (rafId === null) {
    lastTime = performance.now();
    rafId = requestAnimationFrame(physicsTick);
  }
}

function physicsTick(now: number) {
  rafId = null;
  const dt = Math.min(Math.max((now - lastTime) / 1000, 0.001), 0.032);
  lastTime = now;

  for (const fn of Array.from(activeAnimators)) {
    if (!fn(dt)) activeAnimators.delete(fn);
  }

  if (activeAnimators.size > 0) {
    rafId = requestAnimationFrame(physicsTick);
  }
}

/* =========================================================================
   Analytical Rounded-Rect SDF Normal-Map Generator
   - Flat optical center (128, 128) -> 100% distortion-free razor-sharp text
   - Steep refraction bevel strictly on outermost chamfered rim
   ========================================================================= */
function buildNormalMapURI(
  w: number,
  h: number,
  cornerRadius: number,
  bevelPx: number,
  power: number,
): string {
  const c = document.createElement('canvas');
  c.width = w;
  c.height = h;
  const ctx = c.getContext('2d');
  if (!ctx) return '';
  const img = ctx.createImageData(w, h);
  const data = img.data;
  const hw = w * 0.5;
  const hh = h * 0.5;
  const r = Math.min(cornerRadius, hw, hh);
  const bx = hw - r;
  const by = hh - r;

  const sdRoundedBox = (px: number, py: number) => {
    const qx = Math.abs(px) - bx;
    const qy = Math.abs(py) - by;
    const mx = Math.max(qx, 0);
    const my = Math.max(qy, 0);
    return Math.min(Math.max(qx, qy), 0) + Math.hypot(mx, my) - r;
  };

  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const px = x + 0.5 - hw;
      const py = y + 0.5 - hh;
      const d = sdRoundedBox(px, py);
      const inset = Math.max(-d, 0);
      const u = Math.min(inset / bevelPx, 1);
      const rim = 1 - u;

      let nx = 0;
      let ny = 0;
      if (rim > 0.001) {
        const gx = sdRoundedBox(px + 0.5, py) - sdRoundedBox(px - 0.5, py);
        const gy = sdRoundedBox(px, py + 0.5) - sdRoundedBox(px, py - 0.5);
        const len = Math.hypot(gx, gy) || 1;
        const strength = Math.pow(rim, power);
        nx = (gx / len) * strength;
        ny = (gy / len) * strength;
      }

      const idx = (y * w + x) * 4;
      data[idx] = Math.max(0, Math.min(255, Math.round(128 + nx * 118)));
      data[idx + 1] = Math.max(0, Math.min(255, Math.round(128 + ny * 118)));
      data[idx + 2] = 128;
      data[idx + 3] = 255;
    }
  }
  ctx.putImageData(img, 0, 0);
  return c.toDataURL('image/png');
}

export function LiquidGlassFilters() {
  const segMapRef = useRef<SVGFEImageElement>(null);
  const pillMapRef = useRef<SVGFEImageElement>(null);

  useEffect(() => {
    if (segMapRef.current) {
      segMapRef.current.setAttribute('href', buildNormalMapURI(160, 52, 16, 6.0, 2.2));
    }
    if (pillMapRef.current) {
      pillMapRef.current.setAttribute('href', buildNormalMapURI(160, 64, 32, 11.5, 2.2));
    }
  }, []);

  return (
    <svg width="0" height="0" style={{ position: 'absolute', pointerEvents: 'none' }} aria-hidden="true">
      <defs>
        <filter id="lg-seg-refract" x="-3%" y="-3%" width="106%" height="106%" colorInterpolationFilters="sRGB">
          <feImage ref={segMapRef} result="normalMap" preserveAspectRatio="none" />
          <feDisplacementMap in="SourceGraphic" in2="normalMap" scale="5.5" xChannelSelector="R" yChannelSelector="G" />
        </filter>
        <filter id="lg-pill-refract" x="-4%" y="-4%" width="108%" height="108%" colorInterpolationFilters="sRGB">
          <feImage ref={pillMapRef} result="normalMap" preserveAspectRatio="none" />
          <feDisplacementMap in="SourceGraphic" in2="normalMap" scale="6.5" xChannelSelector="R" yChannelSelector="G" />
        </filter>
      </defs>
    </svg>
  );
}

/* =========================================================================
   1. Apple Frosted-Opaque Ceramic Switch (Clean 32px Toggle, Zero Gel Look)
   ========================================================================= */
interface LiquidSwitchProps {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  ariaLabel?: string;
}

export function LiquidSwitch({ checked, onChange, disabled, ariaLabel }: LiquidSwitchProps) {
  const rootRef = useRef<HTMLButtonElement>(null);
  const fillRef = useRef<HTMLDivElement>(null);
  const glyphIRef = useRef<HTMLDivElement>(null);
  const glyphORef = useRef<HTMLDivElement>(null);
  const knobRef = useRef<HTMLDivElement>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;

  const stateRef = useRef({
    on: checked,
    down: false,
    dragging: false,
    pointerId: null as number | null,
    downX: 0,
    startPos: checked ? 1 : 0,
    pos: new Spring(checked ? 1 : 0, 19, 0.9),
    color: new Spring(checked ? 1 : 0, 17, 0.92),
    press: new Spring(0, 20, 0.88),
  });

  const TRACK_W = 54;
  const KNOB_BASE = 26;
  const PAD = 3;
  const TRAVEL = TRACK_W - KNOB_BASE - PAD * 2;

  const applyRender = () => {
    const st = stateRef.current;
    const knobEl = knobRef.current;
    const fillEl = fillRef.current;
    const glyphI = glyphIRef.current;
    const glyphO = glyphORef.current;
    if (!knobEl || !fillEl || !glyphI || !glyphO) return;

    const speed = Math.min(Math.abs(st.pos.velocity) * 0.08, 0.5);
    const stretch = Math.min(Math.max(st.press.value, speed * 0.6), 1);

    const w = KNOB_BASE + stretch * 5.0;
    const h = KNOB_BASE;
    const baseCenterX = PAD + KNOB_BASE * 0.5 + st.pos.value * TRAVEL;
    const centerX = Math.max(PAD + w * 0.5, Math.min(TRACK_W - PAD - w * 0.5, baseCenterX));
    const left = centerX - w * 0.5;
    const top = (32 - h) * 0.5;

    knobEl.style.width = `${w.toFixed(2)}px`;
    knobEl.style.height = `${h.toFixed(2)}px`;
    knobEl.style.transform = `translate3d(${(left - PAD).toFixed(2)}px, ${(top - PAD).toFixed(2)}px, 0)`;

    const c = Math.max(0, Math.min(1, st.color.value));
    fillEl.style.opacity = c.toFixed(3);
    glyphI.style.opacity = Math.max(0, (c - 0.25) / 0.75).toFixed(3);
    glyphO.style.opacity = Math.max(0, (0.75 - c) / 0.75).toFixed(3);
  };

  const tickRef = useRef<AnimatorFn>((dt: number) => {
    const st = stateRef.current;
    const sub = dt / 2;
    for (let i = 0; i < 2; i++) {
      st.pos.step(sub);
      st.color.step(sub);
      st.press.step(sub);
    }
    applyRender();

    if (!st.down && st.pos.isSettled() && st.color.isSettled() && st.press.isSettled()) {
      st.pos.snap();
      st.color.snap();
      st.press.snap();
      applyRender();
      return false;
    }
    return true;
  });

  useEffect(() => {
    const st = stateRef.current;
    if (st.on !== checked) {
      st.on = checked;
      st.pos.target = checked ? 1 : 0;
      st.color.target = checked ? 1 : 0;
      wakePhysics(tickRef.current);
    } else {
      applyRender();
    }
  }, [checked]);

  useLayoutEffect(() => {
    applyRender();
  }, []);

  const commit = (next: boolean) => {
    const st = stateRef.current;
    const changed = st.on !== next;
    st.on = next;
    st.pos.target = next ? 1 : 0;
    st.color.target = next ? 1 : 0;
    wakePhysics(tickRef.current);
    if (changed) onChangeRef.current(next);
  };

  return (
    <button
      ref={rootRef}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      className="lg-switch"
      onPointerDown={(e) => {
        if (disabled || e.button !== 0) return;
        const st = stateRef.current;
        st.down = true;
        st.dragging = false;
        st.pointerId = e.pointerId;
        st.downX = e.clientX;
        st.startPos = st.on ? 1 : 0;
        e.currentTarget.setPointerCapture(e.pointerId);
        st.press.target = 1;
        wakePhysics(tickRef.current);
      }}
      onPointerMove={(e) => {
        const st = stateRef.current;
        if (!st.down || e.pointerId !== st.pointerId) return;
        const dx = e.clientX - st.downX;
        if (Math.abs(dx) > 4) st.dragging = true;
        if (st.dragging) {
          const raw = st.startPos + dx / TRAVEL;
          let clamped = raw;
          if (raw < 0) clamped = raw * 0.14;
          else if (raw > 1) clamped = 1 + (raw - 1) * 0.14;
          st.pos.target = clamped;
          st.color.target = Math.max(0, Math.min(1, raw));
          wakePhysics(tickRef.current);
        }
      }}
      onPointerUp={(e) => {
        const st = stateRef.current;
        if (!st.down || e.pointerId !== st.pointerId) return;
        st.down = false;
        st.pointerId = null;
        st.press.target = 0;
        if (st.dragging) commit(st.pos.target >= 0.5);
        else commit(!st.on);
        st.dragging = false;
        wakePhysics(tickRef.current);
      }}
      onPointerCancel={(e) => {
        const st = stateRef.current;
        if (!st.down || e.pointerId !== st.pointerId) return;
        st.down = false;
        st.dragging = false;
        st.pointerId = null;
        st.press.target = 0;
        st.pos.target = st.on ? 1 : 0;
        st.color.target = st.on ? 1 : 0;
        wakePhysics(tickRef.current);
      }}
      onKeyDown={(e) => {
        if (disabled) return;
        if (e.key === ' ' || e.key === 'Enter') {
          e.preventDefault();
          commit(!stateRef.current.on);
        }
      }}
    >
      <div className="lg-switch-track">
        <div ref={fillRef} className="lg-switch-fill" />
        <div ref={glyphIRef} className="lg-switch-glyph-i" />
        <div ref={glyphORef} className="lg-switch-glyph-o" />
      </div>
      <div ref={knobRef} className="lg-switch-knob" />
    </button>
  );
}

/* =========================================================================
   2. Liquid Glass Segmented Control
      - Concentric Apple R-Corners (13/10px at 40px, 10.5/7.5px at 32px)
      - Flat distortion-free center + edge-bevel-only glass refraction
      - Direct mouse dragging + viscous damping + magnetic detents
   ========================================================================= */
export interface SegOption<T extends string | number> {
  value: T;
  label: React.ReactNode;
}

interface LiquidSegmentedProps<T extends string | number> {
  options: SegOption<T>[];
  value: T;
  onChange: (val: T) => void;
  size?: 'sm' | 'md';
  disabled?: boolean;
}

export function LiquidSegmented<T extends string | number>({
  options,
  value,
  onChange,
  size = 'sm',
  disabled = false,
}: LiquidSegmentedProps<T>) {
  const rootRef = useRef<HTMLDivElement>(null);
  const thumbRef = useRef<HTMLDivElement>(null);
  const btnRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const optionsRef = useRef(options);
  optionsRef.current = options;
  const valueRef = useRef(value);
  valueRef.current = value;

  const stRef = useRef({
    xSpring: new Spring(0, 24, 0.92),
    wSpring: new Spring(64, 24, 0.92),
    liftSpring: new Spring(0, 22, 0.9),
    initialized: false,
    isDown: false,
    isDragging: false,
    pointerId: null as number | null,
    downClientX: 0,
    downIdx: -1,
    grabOffsetInThumb: 0,
    latchedIdx: 0,
    suppressNextClick: false,
  });

  const renderThumb = () => {
    const thumb = thumbRef.current;
    if (!thumb) return;
    const st = stRef.current;
    const vel = Math.abs(st.xSpring.velocity);
    const stretch = Math.min(vel * 0.00022, 0.075);
    const lift = Math.max(0, st.liftSpring.value);
    const scaleX = 1 + stretch + lift * 0.025;
    const scaleY = 1 - stretch * 0.3 + lift * 0.045;
    thumb.style.width = `${st.wSpring.value.toFixed(1)}px`;
    thumb.style.transform = `translate3d(${st.xSpring.value.toFixed(2)}px, 0, 0) scale(${scaleX.toFixed(4)}, ${scaleY.toFixed(4)})`;
  };

  const tickRef = useRef<AnimatorFn>((dt: number) => {
    const st = stRef.current;
    const sub = dt / 2;
    for (let i = 0; i < 2; i++) {
      st.xSpring.step(sub);
      st.wSpring.step(sub);
      st.liftSpring.step(sub);
    }
    renderThumb();
    if (!st.isDown && st.xSpring.isSettled() && st.wSpring.isSettled() && st.liftSpring.isSettled()) {
      st.xSpring.snap();
      st.wSpring.snap();
      st.liftSpring.snap();
      renderThumb();
      return false;
    }
    return true;
  });

  const syncVisualActive = (idx: number) => {
    btnRefs.current.forEach((b, i) => {
      if (b) b.classList.toggle('active', i === idx);
    });
  };

  const measureToIndex = (idx: number, snap = false) => {
    const btn = btnRefs.current[idx];
    if (!btn || btn.offsetWidth === 0) return;
    const st = stRef.current;
    st.latchedIdx = idx;
    st.xSpring.target = btn.offsetLeft;
    st.wSpring.target = btn.offsetWidth;
    if (snap || !st.initialized) {
      st.xSpring.snap();
      st.wSpring.snap();
      st.liftSpring.snap();
      st.initialized = true;
      renderThumb();
    } else {
      wakePhysics(tickRef.current);
    }
  };

  useLayoutEffect(() => {
    const idx = Math.max(0, options.findIndex((o) => o.value === value));
    syncVisualActive(idx);
    measureToIndex(idx, !stRef.current.initialized);
  }, [value, options.length]);

  useEffect(() => {
    const el = rootRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (stRef.current.isDragging) return;
      const idx = Math.max(0, optionsRef.current.findIndex((o) => o.value === valueRef.current));
      measureToIndex(idx, true);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const applyDragAt = (clientX: number) => {
    const el = rootRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const metrics = btnRefs.current
      .map((btn, idx) =>
        btn
          ? { idx, left: btn.offsetLeft, width: btn.offsetWidth, center: btn.offsetLeft + btn.offsetWidth * 0.5 }
          : null,
      )
      .filter((x): x is { idx: number; left: number; width: number; center: number } => x !== null && x.width > 0);
    if (!metrics.length) return;

    const first = metrics[0];
    const last = metrics[metrics.length - 1];
    const st = stRef.current;
    const rawCenter = clientX - rect.left - st.grabOffsetInThumb;

    let nearest = metrics[0];
    let minDist = Infinity;
    for (const m of metrics) {
      const d = Math.abs(rawCenter - m.center);
      if (d < minDist) {
        minDist = d;
        nearest = m;
      }
    }

    if (nearest.idx !== st.latchedIdx) {
      st.latchedIdx = nearest.idx;
      syncVisualActive(nearest.idx);
    }

    let targetLeft: number;
    if (rawCenter < first.center) {
      targetLeft = first.left + (rawCenter - first.center) * 0.14;
    } else if (rawCenter > last.center) {
      targetLeft = last.left + (rawCenter - last.center) * 0.14;
    } else {
      const delta = rawCenter - nearest.center;
      const halfSpan = Math.max(nearest.width * 0.5, 24);
      const norm = Math.max(-1, Math.min(1, delta / halfSpan));
      const dampedOffset = Math.sign(norm) * Math.pow(Math.abs(norm), 1.15) * halfSpan * 0.36;
      targetLeft = nearest.left + dampedOffset;
    }

    st.xSpring.target = targetLeft;
    st.wSpring.target = nearest.width;
    wakePhysics(tickRef.current);
  };

  const finishPointer = (e: React.PointerEvent<HTMLDivElement>, cancelled: boolean) => {
    const st = stRef.current;
    if (!st.isDown || e.pointerId !== st.pointerId) return;
    st.isDown = false;
    st.pointerId = null;
    e.currentTarget.classList.remove('dragging');
    st.liftSpring.target = 0;

    if (st.isDragging) {
      st.isDragging = false;
      st.suppressNextClick = true;
      setTimeout(() => {
        st.suppressNextClick = false;
      }, 0);
      if (!cancelled && optionsRef.current[st.latchedIdx]) {
        const nextVal = optionsRef.current[st.latchedIdx].value;
        measureToIndex(st.latchedIdx, false);
        if (nextVal !== valueRef.current) onChangeRef.current(nextVal);
      } else {
        const curIdx = Math.max(0, optionsRef.current.findIndex((o) => o.value === valueRef.current));
        syncVisualActive(curIdx);
        measureToIndex(curIdx, false);
      }
    } else if (!cancelled && st.downIdx >= 0 && optionsRef.current[st.downIdx]) {
      st.suppressNextClick = true;
      setTimeout(() => {
        st.suppressNextClick = false;
      }, 0);
      const nextVal = optionsRef.current[st.downIdx].value;
      syncVisualActive(st.downIdx);
      measureToIndex(st.downIdx, false);
      if (nextVal !== valueRef.current) onChangeRef.current(nextVal);
    }
    st.downIdx = -1;
    wakePhysics(tickRef.current);
  };

  return (
    <div
      ref={rootRef}
      className={`lg-seg ${size === 'sm' ? 'sm' : ''} ${disabled ? 'disabled' : ''}`}
      onPointerDown={(e) => {
        if (disabled || e.button !== 0) return;
        const el = e.currentTarget;
        const curIdx = Math.max(0, options.findIndex((o) => o.value === value));
        const activeBtn = btnRefs.current[curIdx];
        if (!activeBtn) return;

        const targetBtn = (e.target as HTMLElement).closest('.lg-seg-btn') as HTMLButtonElement | null;
        const downIdx = targetBtn ? btnRefs.current.indexOf(targetBtn) : -1;

        const st = stRef.current;
        st.isDown = true;
        st.isDragging = false;
        st.pointerId = e.pointerId;
        st.downClientX = e.clientX;
        st.downIdx = downIdx;
        st.latchedIdx = curIdx;

        const rect = el.getBoundingClientRect();
        const pointerLocalX = e.clientX - rect.left;
        const activeCenter = activeBtn.offsetLeft + activeBtn.offsetWidth * 0.5;
        const onActivePill =
          pointerLocalX >= activeBtn.offsetLeft && pointerLocalX <= activeBtn.offsetLeft + activeBtn.offsetWidth;
        st.grabOffsetInThumb = onActivePill ? pointerLocalX - activeCenter : 0;

        el.setPointerCapture(e.pointerId);
        st.liftSpring.target = 0.65;
        wakePhysics(tickRef.current);
      }}
      onPointerMove={(e) => {
        const st = stRef.current;
        if (!st.isDown || e.pointerId !== st.pointerId) return;
        if (!st.isDragging && Math.abs(e.clientX - st.downClientX) > 4) {
          st.isDragging = true;
          e.currentTarget.classList.add('dragging');
          st.liftSpring.target = 1;
        }
        if (st.isDragging) applyDragAt(e.clientX);
      }}
      onPointerUp={(e) => finishPointer(e, false)}
      onPointerCancel={(e) => finishPointer(e, true)}
    >
      <div ref={thumbRef} className="lg-seg-thumb" />
      {options.map((opt, idx) => (
        <button
          key={String(opt.value)}
          ref={(el) => {
            btnRefs.current[idx] = el;
          }}
          type="button"
          disabled={disabled}
          className={`lg-seg-btn ${opt.value === value ? 'active' : ''}`}
          onClick={() => {
            if (disabled || stRef.current.suppressNextClick) return;
            if (opt.value !== value) onChange(opt.value);
          }}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

/* =========================================================================
   3. Crystal Liquid Glass Magnifying Slider
   ========================================================================= */
interface LiquidSliderProps {
  min: number;
  max: number;
  value: number;
  onChange: (val: number) => void;
  disabled?: boolean;
  width?: number;
}

export function LiquidSlider({ min, max, value, onChange, disabled = false, width = 116 }: LiquidSliderProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  const fillRef = useRef<HTMLDivElement>(null);
  const thumbRef = useRef<HTMLDivElement>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;

  const stRef = useRef({
    val: value,
    dragging: false,
    pointerId: null as number | null,
    pressSpring: new Spring(0, 19, 0.88),
  });

  const renderSlider = () => {
    const fill = fillRef.current;
    const thumb = thumbRef.current;
    if (!fill || !thumb) return;
    const st = stRef.current;
    const p = Math.max(0, Math.min(1, (st.val - min) / (max - min)));
    fill.style.width = `${(p * 100).toFixed(2)}%`;
    const lift = Math.max(0, Math.min(1, st.pressSpring.value));
    const w = 28 + lift * 8;
    const h = 18 + lift * 5;
    thumb.style.left = `${(p * 100).toFixed(2)}%`;
    thumb.style.width = `${w.toFixed(1)}px`;
    thumb.style.height = `${h.toFixed(1)}px`;
    thumb.style.setProperty('--lift', lift.toFixed(3));
  };

  const tickRef = useRef<AnimatorFn>((dt: number) => {
    const st = stRef.current;
    const sub = dt / 2;
    for (let i = 0; i < 2; i++) st.pressSpring.step(sub);
    renderSlider();
    if (!st.dragging && st.pressSpring.isSettled()) {
      st.pressSpring.snap();
      renderSlider();
      return false;
    }
    return true;
  });

  useEffect(() => {
    stRef.current.val = value;
    renderSlider();
  }, [value, min, max]);

  useLayoutEffect(() => {
    renderSlider();
  }, []);

  const updateFromClientX = (clientX: number) => {
    const el = rootRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const next = Math.round(min + ratio * (max - min));
    if (next !== stRef.current.val) {
      stRef.current.val = next;
      renderSlider();
      onChangeRef.current(next);
    }
  };

  return (
    <div
      ref={rootRef}
      className={`lg-slider ${disabled ? 'disabled' : ''}`}
      style={{ width }}
      onPointerDown={(e) => {
        if (disabled || e.button !== 0) return;
        const st = stRef.current;
        st.dragging = true;
        st.pointerId = e.pointerId;
        e.currentTarget.setPointerCapture(e.pointerId);
        st.pressSpring.target = 1;
        updateFromClientX(e.clientX);
        wakePhysics(tickRef.current);
      }}
      onPointerMove={(e) => {
        const st = stRef.current;
        if (!st.dragging || e.pointerId !== st.pointerId) return;
        updateFromClientX(e.clientX);
      }}
      onPointerUp={(e) => {
        const st = stRef.current;
        if (!st.dragging || e.pointerId !== st.pointerId) return;
        st.dragging = false;
        st.pointerId = null;
        st.pressSpring.target = 0;
        wakePhysics(tickRef.current);
      }}
      onPointerCancel={(e) => {
        const st = stRef.current;
        if (!st.dragging || e.pointerId !== st.pointerId) return;
        st.dragging = false;
        st.pointerId = null;
        st.pressSpring.target = 0;
        wakePhysics(tickRef.current);
      }}
    >
      <div className="lg-slider-rail">
        <div ref={fillRef} className="lg-slider-fill" />
      </div>
      <div ref={thumbRef} className="lg-slider-thumb" />
    </div>
  );
}

/* =========================================================================
   4. Tactile Apple R-Corner Frosted Button
   ========================================================================= */
interface GlassButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: 'default' | 'primary' | 'danger';
  size?: 'sm' | 'md' | 'lg';
}

export function GlassButton({
  variant = 'default',
  size = 'md',
  className = '',
  disabled,
  onPointerDown,
  onPointerUp,
  onPointerLeave,
  onPointerCancel,
  ...rest
}: GlassButtonProps) {
  const btnRef = useRef<HTMLButtonElement>(null);
  const springRef = useRef(new Spring(1, 22, 0.88));
  const tickRef = useRef<AnimatorFn>((dt: number) => {
    const s = springRef.current;
    const el = btnRef.current;
    s.step(dt);
    if (el) el.style.transform = `scale(${s.value.toFixed(4)})`;
    if (s.isSettled()) {
      s.snap();
      if (el) el.style.transform = '';
      return false;
    }
    return true;
  });

  const cls = [
    'lg-btn',
    size === 'sm' ? 'sm' : size === 'lg' ? 'lg' : '',
    variant === 'primary' ? 'primary' : variant === 'danger' ? 'danger' : '',
    className,
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <button
      ref={btnRef}
      type="button"
      disabled={disabled}
      className={cls}
      onPointerDown={(e) => {
        if (!disabled) {
          springRef.current.target = 0.962;
          wakePhysics(tickRef.current);
        }
        onPointerDown?.(e);
      }}
      onPointerUp={(e) => {
        springRef.current.target = 1;
        wakePhysics(tickRef.current);
        onPointerUp?.(e);
      }}
      onPointerLeave={(e) => {
        springRef.current.target = 1;
        wakePhysics(tickRef.current);
        onPointerLeave?.(e);
      }}
      onPointerCancel={(e) => {
        springRef.current.target = 1;
        wakePhysics(tickRef.current);
        onPointerCancel?.(e);
      }}
      {...rest}
    />
  );
}
