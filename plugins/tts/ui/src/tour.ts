/** Minimal interactive guide engine for the plugin UI: a spotlight hole over
 * the target element plus a popover card. Dependency-free (driver.js cannot
 * reach into this sandboxed frame from the host, so the tour lives inside the
 * page). Static hint text moves here: read once, interactively, then gone. */
export interface TourStep {
  selector: string;
  title: string;
  body: string;
  /** Runs before measuring the target: switch tabs, open sections. */
  prepare?: () => void;
}

export interface TourHandle {
  stop(): void;
  active(): boolean;
}

export function startTour(steps: TourStep[], labels: { next: string; back: string; done: string; skip: string }): TourHandle {
  let index = 0;
  let closed = false;
  const overlay = document.createElement('div');
  overlay.className = 'tour-overlay';
  const hole = document.createElement('div');
  hole.className = 'tour-hole';
  const pop = document.createElement('div');
  pop.className = 'tour-pop';
  pop.setAttribute('role', 'dialog');
  overlay.append(hole, pop);

  function target(step: TourStep): Element | null {
    return document.querySelector(step.selector);
  }

  function place() {
    const step = steps[index];
    if (!step) { stop(); return; }
    step.prepare?.();
    const el = target(step);
    if (!el) { index += 1; place(); return; }
    el.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    const rect = el.getBoundingClientRect();
    const pad = 6;
    hole.style.top = `${rect.top - pad}px`;
    hole.style.left = `${rect.left - pad}px`;
    hole.style.width = `${rect.width + pad * 2}px`;
    hole.style.height = `${rect.height + pad * 2}px`;
    pop.innerHTML = '';
    const h = document.createElement('strong');
    h.textContent = step.title;
    const p = document.createElement('p');
    p.textContent = step.body;
    const row = document.createElement('div');
    row.className = 'tour-pop__row';
    const skip = document.createElement('button');
    skip.type = 'button';
    skip.className = 'tour-pop__skip';
    skip.textContent = labels.skip;
    skip.onclick = () => stop();
    const back = document.createElement('button');
    back.type = 'button';
    back.textContent = labels.back;
    back.disabled = index === 0;
    back.onclick = () => { index -= 1; place(); };
    const next = document.createElement('button');
    next.type = 'button';
    next.className = 'primary';
    next.textContent = index === steps.length - 1 ? labels.done : labels.next;
    next.onclick = () => { index += 1; place(); };
    row.append(skip, back, next);
    pop.append(h, p, row);
    const top = rect.bottom + 10;
    const fitsBelow = top + 140 < window.innerHeight;
    pop.style.top = `${fitsBelow ? top : Math.max(8, rect.top - 150)}px`;
    pop.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 300))}px`;
  }

  function stop() {
    if (closed) return;
    closed = true;
    overlay.remove();
    window.removeEventListener('resize', place);
  }

  overlay.addEventListener('click', (event) => {
    if (event.target === overlay) stop();
  });
  window.addEventListener('resize', place);
  document.body.append(overlay);
  place();
  return { stop, active: () => !closed };
}
