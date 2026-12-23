// 修改点：将预览版双向半高换位拖动移植到正式端：
// 1) 移动达到 4px 阈值后整行浮起跟手，动态几何与位移全部经 Web Animations API 驱动，零内联 style 以满足严格 CSP；
// 2) 以浮层前缘穿过相邻行真实半高为换位阈值，兼容变高行、卡片间距与列表头区，逆向跨回同一中线保留 4px 防抖缓冲；
// 3) 保留 bindRuleDrag(list, reorder) 签名、.rule-list > .rule-card / .drag-handle / sticky .rule-footer 边缘滚屏及异常恢复语义。

const DRAG_THRESHOLD = 4;
const REVERSE_HYSTERESIS = 4;
const EDGE_ZONE = 40;
const SCROLL_STEP = 12;
const SWAP_DURATION_MS = 145;

interface SlotEdge {
  up: number;
  down: number;
}

type KeyframeStyles = Record<string, string>;

function findScrollContainer(list: HTMLElement, view: Window): HTMLElement | null {
  const content = typeof list.closest === "function" ? list.closest<HTMLElement>(".content") : null;
  if (content) return content;
  let current = list.parentElement ?? null;
  while (current) {
    if (
      typeof current.scrollHeight === "number"
      && typeof current.clientHeight === "number"
      && current.scrollHeight > current.clientHeight
    ) {
      const overflowY = typeof view.getComputedStyle === "function"
        ? view.getComputedStyle(current).overflowY
        : "auto";
      if (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") {
        return current;
      }
    }
    current = current.parentElement ?? null;
  }
  return null;
}

// 修改点：以浮层前缘（下移看下缘、上移看上缘）穿过邻行一半为准；反向按换位后槽位计算，避开过渡动画坐标漂移。
function nextSlot(
  index: number,
  edges: readonly SlotEdge[],
  top: number,
  bottom: number,
  direction: number,
): number {
  if (direction > 0) {
    while (index < edges.length && bottom >= edges[index].down) index++;
  } else if (direction < 0) {
    while (index > 0 && top <= edges[index - 1].up) index--;
  }
  return index;
}

// 修改点：使用 Web Animations API（duration: 0, fill: "forwards"）设置动态几何与位移，完全不触碰内联 style 属性。
function pinStyles(node: HTMLElement, styles: KeyframeStyles): Animation | undefined {
  if (typeof node.animate !== "function") return undefined;
  return node.animate([styles, styles], { duration: 0, fill: "forwards" });
}

export function bindRuleDrag(list: HTMLElement, reorder: (from: number, to: number) => void) {
  const doc = list.ownerDocument;
  const view = doc.defaultView!;
  let cancel: (() => void) | undefined;

  list.addEventListener("pointerdown", (start) => {
    if (cancel || !start.isPrimary || start.button !== 0 || start.ctrlKey) return;
    const handle = (start.target as Element).closest<HTMLElement>(".drag-handle");
    if (!handle) return;
    const cards = Array.from(list.querySelectorAll<HTMLElement>(":scope > .rule-card"));
    const from = cards.findIndex(card => card === handle.closest(".rule-card"));
    if (from < 0 || cards.length < 2) return;
    const source = cards[from];

    const id = start.pointerId;
    start.preventDefault();
    handle.setPointerCapture(id);

    const rects = cards.map((card) => card.getBoundingClientRect());
    const sourceRect = rects[from];
    const listRect0 = list.getBoundingClientRect();
    // 修改点：正式端 .rule-list 顶部包含标题与提示节点，以首张 .rule-card 为卡片区基准偏移。
    const baseOffset = rects[0].top - listRect0.top;
    const gap = Math.max(0, rects[1].top - rects[0].bottom);
    const step = sourceRect.height + gap;
    const totalHeight = rects[cards.length - 1].bottom - rects[0].top;
    const tailAnchor = cards[cards.length - 1].nextSibling ?? null;

    const others: HTMLElement[] = [];
    const edges: SlotEdge[] = [];
    let offset = 0;
    cards.forEach((card, i) => {
      if (card === source) return;
      others.push(card);
      const h = rects[i].height;
      const up = offset + h / 2;
      offset += h + gap;
      edges.push({ up, down: up + step });
    });

    const session = new AbortController();
    const options = { signal: session.signal, capture: true };
    const scrollContainer = findScrollContainer(list, view);
    const reducedMotion = Boolean(view.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches);

    let index = from;
    let lastTop = sourceRect.top - (listRect0.top + baseOffset);
    let reverseEdge: number | undefined;
    let point = start;
    let slot: HTMLElement | undefined;
    let slotAnim: Animation | undefined;
    let boxAnim: Animation | undefined;
    let moveAnim: Animation | undefined;
    const rowAnims = new Set<Animation>();
    let frame: number | undefined;

    function getVisibleBounds() {
      const footer = list.nextElementSibling?.getBoundingClientRect();
      if (scrollContainer) {
        const cr = scrollContainer.getBoundingClientRect();
        const bottom = footer?.height ? Math.min(cr.bottom, footer.top) : cr.bottom;
        return { top: cr.top, bottom };
      }
      const bottom = footer?.height ? Math.min(view.innerHeight, footer.top) : view.innerHeight;
      return { top: 0, bottom };
    }

    function isValidDrop(x: number, y: number): boolean {
      const listRect = list.getBoundingClientRect();
      const visible = getVisibleBounds();
      const areaTop = Math.max(visible.top, listRect.top + baseOffset);
      const areaBottom = Math.min(visible.bottom, listRect.top + baseOffset + totalHeight);
      if (y < areaTop || y >= areaBottom) return false;
      if (
        typeof listRect.left === "number"
        && typeof listRect.right === "number"
        && (x < listRect.left || x >= listRect.right)
      ) {
        return false;
      }
      const hitNode = doc.elementFromPoint(x, y);
      if (!hitNode) return false;
      if (typeof list.contains === "function" && !list.contains(hitNode)) return false;
      return true;
    }

    function activate() {
      slot = doc.createElement("div");
      slot.className = "rule-drag-placeholder";
      slot.setAttribute("aria-hidden", "true");
      slotAnim = pinStyles(slot, { height: `${sourceRect.height}px` });
      // 只移动占位节点，保留捕获指针的源卡片与手柄在 DOM 中，松开前绝不改写规则数据。
      list.insertBefore(slot, source);
      boxAnim = pinStyles(source, {
        left: `${sourceRect.left}px`,
        top: `${sourceRect.top}px`,
        width: `${sourceRect.width}px`,
        height: `${sourceRect.height}px`,
      });
      source.classList.add("dragging");
      doc.body?.classList.add("rule-dragging");
    }

    function draw() {
      const listRect = list.getBoundingClientRect();
      const dy = point.clientY - start.clientY;
      const top = sourceRect.top + dy - (listRect.top + baseOffset);
      const bottom = top + sourceRect.height;

      if (slot) {
        const nextMove = pinStyles(source, { transform: `translateY(${dy}px)` });
        moveAnim?.cancel();
        moveAnim = nextMove;
      }

      const next = nextSlot(index, edges, top, bottom, top - lastTop);
      lastTop = top;
      if (next === index) return;

      // 修改点：仅逆向跨回刚刚跨过的那条中线时留 4px 缓冲，首次换位仍在准确半高触发，兼顾卡片间距。
      const edge = next > index ? next - 1 : next;
      const overshoot = next > index ? bottom - edges[edge].down : edges[edge].up - top;
      if (Math.abs(next - index) === 1 && edge === reverseEdge && overshoot < REVERSE_HYSTERESIS) return;
      reverseEdge = edge;

      if (slot) {
        const moving = others.slice(Math.min(next, index), Math.max(next, index));
        list.insertBefore(slot, others[next] ?? tailAnchor);
        if (!reducedMotion) {
          const delta = next > index ? step : -step;
          for (const row of moving) {
            if (typeof row.animate !== "function") continue;
            const anim = row.animate(
              [{ transform: `translateY(${delta}px)` }, { transform: "translateY(0)" }],
              { duration: SWAP_DURATION_MS, easing: "ease-out" },
            );
            rowAnims.add(anim);
            if (typeof anim.addEventListener === "function") {
              anim.addEventListener("finish", () => rowAnims.delete(anim), { once: true });
              anim.addEventListener("cancel", () => rowAnims.delete(anim), { once: true });
            }
          }
        }
      }
      index = next;
    }

    function scroll() {
      frame = undefined;
      if (!slot) return;
      const y = point.clientY;
      const visible = getVisibleBounds();
      const bounds = list.getBoundingClientRect();
      const areaTop = bounds.top + baseOffset;
      const areaBottom = areaTop + totalHeight;
      let scrolled = false;

      if (scrollContainer) {
        const maxScrollTop = Math.max(0, scrollContainer.scrollHeight - scrollContainer.clientHeight);
        const canScrollUp = scrollContainer.scrollTop > 0 && areaTop < visible.top;
        const canScrollDown = scrollContainer.scrollTop < maxScrollTop && areaBottom > visible.bottom;
        const dy = y < visible.top + EDGE_ZONE && canScrollUp
          ? -SCROLL_STEP
          : y > visible.bottom - EDGE_ZONE && canScrollDown
          ? SCROLL_STEP
          : 0;
        if (dy) {
          const before = scrollContainer.scrollTop;
          const nextTop = Math.max(0, Math.min(maxScrollTop, before + dy));
          if (nextTop !== before) {
            scrollContainer.scrollTop = nextTop;
            scrolled = true;
          }
        }
      } else {
        const dy = y < EDGE_ZONE && areaTop < 0
          ? -SCROLL_STEP
          : y > visible.bottom - EDGE_ZONE && areaBottom > visible.bottom
          ? SCROLL_STEP
          : 0;
        if (dy) {
          const beforeY = typeof view.scrollY === "number" ? view.scrollY : undefined;
          const beforeTop = bounds.top;
          view.scrollBy(0, dy);
          const afterTop = list.getBoundingClientRect().top;
          const afterY = typeof view.scrollY === "number" ? view.scrollY : undefined;
          scrolled = afterTop !== beforeTop || (beforeY !== undefined && afterY !== beforeY);
        }
      }

      if (!scrolled) return;
      draw();
      frame = view.requestAnimationFrame(scroll);
    }

    const cleanup = (suppressClick: boolean) => {
      session.abort();
      cancel = undefined;
      if (frame !== undefined) {
        view.cancelAnimationFrame(frame);
        frame = undefined;
      }
      if (handle.hasPointerCapture(id)) handle.releasePointerCapture(id);

      const hadDrag = Boolean(slot);
      if (slot) {
        slot.remove();
        slot = undefined;
      }
      slotAnim?.cancel();
      slotAnim = undefined;
      boxAnim?.cancel();
      boxAnim = undefined;
      moveAnim?.cancel();
      moveAnim = undefined;
      for (const anim of rowAnims) anim.cancel();
      rowAnims.clear();

      source.classList.remove("dragging");
      doc.body?.classList.remove("rule-dragging");

      if (hadDrag && suppressClick) {
        // 修改点：真正拖动释放后拦截紧随的合成 click，避免误触发行选中或编辑；未达 4px 阈值的普通点击不受影响。
        const suppress = (clickEvent: Event) => {
          clickEvent.preventDefault();
          clickEvent.stopImmediatePropagation();
        };
        list.addEventListener("click", suppress, { capture: true, once: true });
        view.setTimeout(() => list.removeEventListener("click", suppress, { capture: true }), 0);
      }
    };

    const finish = () => cleanup(true);
    cancel = finish;

    const interrupt = (event: PointerEvent) => {
      if (event.pointerId === id) finish();
    };

    handle.addEventListener("lostpointercapture", interrupt, options);
    view.addEventListener("pointercancel", interrupt, options);
    // 修改点：不在捕获阶段监听 blur，避免子控件焦点转移触发的 blur 误取消拖动，仅响应窗口自身失焦。
    view.addEventListener("blur", finish, { signal: session.signal });
    view.addEventListener("resize", finish, options);
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("visibilitychange", () => {
        if (doc.hidden) finish();
      }, options);
    }
    view.addEventListener("keydown", (event) => {
      if (event.key === "Escape" || event.key === "Tab") finish();
    }, options);

    view.addEventListener("pointermove", (event) => {
      if (event.pointerId !== id) return;
      point = event;
      if (!slot) {
        if (Math.hypot(event.clientX - start.clientX, event.clientY - start.clientY) < DRAG_THRESHOLD) return;
        activate();
      }
      draw();
      if (frame === undefined) frame = view.requestAnimationFrame(scroll);
    }, options);

    view.addEventListener("pointerup", (event) => {
      if (event.pointerId !== id) return;
      point = event;
      const movedEnough = Boolean(slot)
        || Math.hypot(event.clientX - start.clientX, event.clientY - start.clientY) >= DRAG_THRESHOLD;
      if (movedEnough) draw();
      const valid = movedEnough && isValidDrop(event.clientX, event.clientY);
      const targetIndex = index;
      finish();
      if (valid && targetIndex !== from) reorder(from, targetIndex);
    }, options);
  });

  return () => cancel?.();
}
