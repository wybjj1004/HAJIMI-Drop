import assert from "node:assert/strict";
import { test } from "node:test";
import { move, ProfileEditor } from "../api/profiles.ts";
import { bindRuleDrag } from "./ruleDrag.ts";

// 修改点：升级拖拽测试夹具，完整模拟 DOM 节点顺序、实时流式几何（支持变高行/头区/间距）、
// Web Animations 追踪与严格 CSP（禁止任何内联 style 读写）断言。
class MockClassList extends Set<string> {
  remove(name: string) {
    this.delete(name);
  }
  contains(name: string) {
    return this.has(name);
  }
}

interface RecordedAnimation {
  node: MockNode;
  keyframes: Record<string, string>[];
  options: KeyframeAnimationOptions | undefined;
  canceled: boolean;
  cancel(): void;
  addEventListener(): void;
}

interface MockNode {
  tag: string;
  className: string;
  classList: MockClassList;
  attributes: Map<string, string>;
  animations: RecordedAnimation[];
  height: number;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
  animate(keyframes: Record<string, string>[], options?: KeyframeAnimationOptions): RecordedAnimation;
  remove(): void;
  readonly nextSibling: MockNode | null;
  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number };
}

function guardInlineStyle(node: object) {
  Object.defineProperty(node, "style", {
    configurable: true,
    get() {
      throw new Error("Strict CSP violation: inline style access is forbidden");
    },
    set() {
      throw new Error("Strict CSP violation: inline style mutation is forbidden");
    },
  });
}

interface FixtureOptions {
  heights?: number[];
  gap?: number;
  headerHeight?: number;
  listLeft?: number;
  listWidth?: number;
  listTop?: number;
  footerTop?: number;
  reducedMotion?: boolean;
  scrollableContainer?: {
    initialScrollTop?: number;
    containerTop?: number;
    clientHeight?: number;
    scrollHeight?: number;
    listOffsetTop?: number;
    useContentClass?: boolean;
  };
}

function fixture(options: FixtureOptions = {}) {
  const heights = options.heights ?? [100, 100, 100];
  const gap = options.gap ?? 0;
  const headerHeight = options.headerHeight ?? 0;
  const listLeft = options.listLeft ?? 20;
  const listWidth = options.listWidth ?? 400;
  const sc = options.scrollableContainer;
  const containerTop = sc?.containerTop ?? 0;
  const clientHeight = sc?.clientHeight ?? 511;
  const footerTop = options.footerTop ?? (containerTop + clientHeight);
  const initialListTop = sc
    ? containerTop + (sc.listOffsetTop ?? 80)
    : (options.listTop ?? 180);

  const names = heights.map((_, i) => ["Sort", "Archive", "Final pass", "Backup", "Cleanup"][i] ?? `Rule ${i + 1}`);
  const json = JSON.stringify({
    id: "p",
    name: "P",
    schema_version: 1,
    rules: names.map((name) => ({ id: name, name, actions: [], conditions: [] })),
  });
  const editor = new ProfileEditor({ profiles: [["p", "P"]], path: null, json });
  const rules = editor.draft!.rules;

  let scroll = 0;
  let windowScrollCalls = 0;
  let captured: number | undefined;
  let frame: FrameRequestCallback | undefined;
  let frameId = 0;
  const pendingTimers: Array<() => void> = [];
  const blurCaptureFlags: boolean[] = [];
  const allAnimations: RecordedAnimation[] = [];

  const container = sc
    ? {
      scrollTop: sc.initialScrollTop ?? 200,
      clientHeight,
      scrollHeight: sc.scrollHeight ?? 1200,
      parentElement: null as unknown,
      getBoundingClientRect: () => ({
        left: 0,
        top: containerTop,
        right: listLeft + listWidth + 40,
        bottom: containerTop + clientHeight,
        width: listLeft + listWidth + 40,
        height: clientHeight,
      }),
    }
    : null;

  function currentListTop() {
    if (container) return initialListTop - container.scrollTop;
    return initialListTop - scroll;
  }

  const children: MockNode[] = [];

  function parseHeightFromAnimations(node: MockNode): number {
    for (let i = node.animations.length - 1; i >= 0; i--) {
      const anim = node.animations[i];
      if (anim.canceled) continue;
      const last = anim.keyframes[anim.keyframes.length - 1];
      if (last && typeof last.height === "string") {
        const parsed = Number.parseFloat(last.height);
        if (Number.isFinite(parsed)) return parsed;
      }
    }
    return node.height;
  }

  function flowNodes(): MockNode[] {
    // 浮起中的 .rule-card (position: fixed) 脱离文档流，不参与流内几何排布。
    return children.filter((node) => !node.classList.has("dragging"));
  }

  function rectForNode(target: MockNode) {
    let cursor = currentListTop() + headerHeight;
    let seenFlow = false;
    for (const node of flowNodes()) {
      const h = parseHeightFromAnimations(node);
      if (seenFlow) cursor += gap;
      if (node === target) {
        return {
          left: listLeft,
          top: cursor,
          right: listLeft + listWidth,
          bottom: cursor + h,
          width: listWidth,
          height: h,
        };
      }
      cursor += h;
      seenFlow = true;
    }
    return {
      left: listLeft,
      top: currentListTop() + headerHeight,
      right: listLeft + listWidth,
      bottom: currentListTop() + headerHeight + target.height,
      width: listWidth,
      height: target.height,
    };
  }

  function totalFlowHeight() {
    const flow = flowNodes();
    if (!flow.length) return headerHeight;
    let total = headerHeight;
    flow.forEach((node, i) => {
      if (i > 0) total += gap;
      total += parseHeightFromAnimations(node);
    });
    return total;
  }

  function makeNode(tag: string, cls: string, height: number): MockNode {
    const classList = new MockClassList(cls ? cls.split(/\s+/).filter(Boolean) : []);
    const node: MockNode = {
      tag,
      get className() {
        return [...classList].join(" ");
      },
      set className(value: string) {
        classList.clear();
        for (const token of value.split(/\s+/).filter(Boolean)) classList.add(token);
      },
      classList,
      attributes: new Map<string, string>(),
      animations: [],
      height,
      setAttribute(name: string, value: string) {
        if (name.toLowerCase() === "style") {
          throw new Error("Strict CSP violation: setAttribute('style') is forbidden");
        }
        this.attributes.set(name, value);
      },
      removeAttribute(name: string) {
        this.attributes.delete(name);
      },
      animate(keyframes: Record<string, string>[], animOptions?: KeyframeAnimationOptions) {
        const record: RecordedAnimation = {
          node,
          keyframes,
          options: animOptions,
          canceled: false,
          cancel() {
            record.canceled = true;
          },
          addEventListener() {},
        };
        node.animations.push(record);
        allAnimations.push(record);
        return record;
      },
      remove() {
        const idx = children.indexOf(node);
        if (idx >= 0) children.splice(idx, 1);
      },
      get nextSibling() {
        const idx = children.indexOf(node);
        return idx >= 0 && idx + 1 < children.length ? children[idx + 1] : null;
      },
      getBoundingClientRect() {
        return rectForNode(node);
      },
    };
    guardInlineStyle(node);
    return node;
  }

  const cards = heights.map((h) => {
    const card = makeNode("article", "rule-card", h);
    children.push(card);
    return card;
  });

  const handles = cards.map((card) =>
    Object.assign(new EventTarget(), {
      closest: (selector?: string) => (!selector || selector === ".rule-card" ? card : null),
      setPointerCapture(id: number) {
        captured = id;
      },
      hasPointerCapture(id: number) {
        return captured === id;
      },
      releasePointerCapture() {
        captured = undefined;
      },
    })
  );

  const body = { classList: new MockClassList() };
  const viewTarget = new EventTarget();
  const rawAddEventListener = viewTarget.addEventListener.bind(viewTarget);
  const view = Object.assign(viewTarget, {
    innerHeight: containerTop + clientHeight,
    get scrollY() {
      return scroll;
    },
    getComputedStyle: () => ({ overflowY: "auto" }),
    matchMedia: (query: string) => ({
      matches: Boolean(options.reducedMotion && query.includes("prefers-reduced-motion")),
    }),
    scrollBy(_x: number, dy: number) {
      windowScrollCalls++;
      scroll += dy;
    },
    requestAnimationFrame(fn: FrameRequestCallback) {
      frame = fn;
      return ++frameId;
    },
    cancelAnimationFrame() {
      frame = undefined;
    },
    setTimeout(fn: () => void) {
      pendingTimers.push(fn);
      return pendingTimers.length;
    },
    addEventListener(type: string, listener: EventListenerOrEventListenerObject, listenerOptions?: boolean | AddEventListenerOptions) {
      if (type === "blur") {
        const cap = typeof listenerOptions === "boolean" ? listenerOptions : Boolean(listenerOptions?.capture);
        blurCaptureFlags.push(cap);
      }
      rawAddEventListener(type, listener, listenerOptions);
    },
  });

  const listTarget = new EventTarget();
  const list = Object.assign(listTarget, {
    isConnected: true,
    parentElement: container,
    children,
    closest: (selector: string) =>
      container && (sc?.useContentClass ?? true) && selector === ".content" ? container : null,
    contains(node: unknown) {
      return node === list || children.includes(node as MockNode);
    },
    insertBefore(node: MockNode, ref: MockNode | null) {
      const existing = children.indexOf(node);
      if (existing >= 0) children.splice(existing, 1);
      if (!ref) {
        children.push(node);
      } else {
        const refIdx = children.indexOf(ref);
        if (refIdx >= 0) children.splice(refIdx, 0, node);
        else children.push(node);
      }
      return node;
    },
    querySelectorAll: (selector: string) =>
      selector === ":scope > .rule-card"
        ? children.filter((node) => node.classList.has("rule-card"))
        : [],
    nextElementSibling: {
      getBoundingClientRect: () => ({
        left: 0,
        top: footerTop,
        right: listLeft + listWidth,
        bottom: containerTop + clientHeight,
        width: listLeft + listWidth,
        height: Math.max(0, containerTop + clientHeight - footerTop),
      }),
    },
    getBoundingClientRect: () => {
      const top = currentListTop();
      const total = totalFlowHeight();
      return {
        left: listLeft,
        top,
        right: listLeft + listWidth,
        bottom: top + total,
        width: listWidth,
        height: total,
      };
    },
    ownerDocument: {
      defaultView: view,
      body,
      hidden: false,
      addEventListener: () => {},
      createElement(tag: string) {
        return makeNode(tag, "", 0);
      },
      elementFromPoint(x: number, y: number) {
        const visibleTop = container ? containerTop : 0;
        if (x < listLeft || x >= listLeft + listWidth || y < visibleTop || y >= footerTop) return null;
        const listRect = list.getBoundingClientRect();
        if (y < listRect.top || y >= listRect.bottom) return null;
        for (const node of flowNodes()) {
          const r = node.getBoundingClientRect();
          if (y >= r.top && y < r.bottom) return node;
        }
        return list;
      },
    },
  });

  let commits = 0;
  const cancel = bindRuleDrag(list as unknown as HTMLElement, (from, to) => {
    commits++;
    move(rules, from, to);
  });

  function pointer(type: string, y: number, x = listLeft + 80, id = 7) {
    return Object.assign(new Event(type, { cancelable: true }), {
      clientX: x,
      clientY: y,
      button: 0,
      isPrimary: true,
      pointerId: id,
    });
  }

  function start(i: number, part = "title", customY?: number) {
    const r = cards[i].getBoundingClientRect();
    const y = customY ?? r.top + 30;
    const event = pointer("pointerdown", y);
    Object.defineProperty(event, "target", {
      value: {
        closest: (selector: string) => (selector === ".drag-handle" && part !== "arrow" ? handles[i] : null),
      },
    });
    list.dispatchEvent(event);
    return event.defaultPrevented;
  }

  function send(type: string, y: number, x = listLeft + 80, id = 7) {
    view.dispatchEvent(pointer(type, y, x, id));
  }

  function visualOrder(): string[] {
    return flowNodes().map((node) => {
      if (node.classList.has("rule-drag-placeholder")) return "[SLOT]";
      const idx = cards.indexOf(node);
      return idx >= 0 ? names[idx] : node.tag;
    });
  }

  return {
    editor,
    view,
    list,
    body,
    container,
    handles,
    cards,
    cancel,
    start,
    send,
    visualOrder,
    blurCaptureFlags,
    allAnimations,
    flushTimers() {
      while (pendingTimers.length) pendingTimers.shift()!();
    },
    tick() {
      const fn = frame;
      frame = undefined;
      fn?.(0);
    },
    get placeholder() {
      return children.find((node) => node.classList.has("rule-drag-placeholder")) ?? null;
    },
    get scroll() {
      return scroll;
    },
    get windowScrollCalls() {
      return windowScrollCalls;
    },
    get captured() {
      return captured;
    },
    get commits() {
      return commits;
    },
    get order() {
      return rules.map((r) => r.name);
    },
  };
}

// 1. 保留原语义：直接松手按最终落点一次提交，重复 pointerup 不重复提交
for (
  const [from, y, expected] of [
    [1, 230, ["Archive", "Sort", "Final pass"]],
    [0, 330, ["Archive", "Sort", "Final pass"]],
    [2, 230, ["Final pass", "Sort", "Archive"]],
  ] as const
) {
  test(`release from rule ${from + 1} at y=${y} uses the final hit with no intermediate move`, () => {
    const f = fixture();
    assert.ok(f.start(from, from === 0 ? "grip" : "title"));
    assert.equal(f.captured, 7);
    f.send("pointerup", y, 320);
    f.send("pointerup", y, 320);
    assert.deepEqual(f.order, expected);
    assert.equal(f.commits, 1);
    assert.ok(f.editor.backup());
    assert.equal(f.captured, undefined);
  });
}

// 2. 4px 阈值后才浮起；低于 4px 不浮起、不建占位符、不提交、不吞点击
test("movement below 4px never lifts the card, creates no placeholder, and preserves clicks", () => {
  const f = fixture();
  assert.ok(f.start(0));
  f.send("pointermove", 213, 100); // dy = 3px < 4px
  assert.equal(f.cards[0].classList.has("dragging"), false);
  assert.equal(f.body.classList.has("rule-dragging"), false);
  assert.equal(f.placeholder, null);
  f.send("pointerup", 213, 100);
  assert.equal(f.commits, 0);
  assert.equal(f.captured, undefined);

  let clickDelivered = false;
  f.list.addEventListener("click", () => {
    clickDelivered = true;
  }, { once: true });
  f.list.dispatchEvent(new Event("click", { cancelable: true }));
  assert.equal(clickDelivered, true);
});

// 3. 保留原语义 + 浮起后视觉交换不改模型、忽略副指针、释放一次提交并抑制拖动后的误 click
test("visual swap does not mutate draft, arrows never capture, foreign pointer ignored, release commits once", () => {
  const f = fixture();
  assert.equal(f.start(0, "arrow"), false);
  assert.equal(f.captured, undefined);

  f.start(0); // startY = 210, card0=[180,280], card1=[280,380], card2=[380,480]
  f.send("pointermove", 310); // dy=+100 => top=100, bottom=200 >= 150 (card1 中线)
  assert.ok(f.cards[0].classList.has("dragging"));
  assert.ok(f.body.classList.has("rule-dragging"));
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);
  assert.equal(f.editor.dirty, false);
  assert.equal(f.commits, 0);

  // 不同 pointerId 绝不干扰当前拖动
  f.send("pointerup", 410, 100, 99);
  assert.equal(f.captured, 7);
  assert.equal(f.commits, 0);

  // 释放到第 3 行后一次性提交，并彻底清理类名、占位符和动画
  f.send("pointerup", 410);
  assert.deepEqual(f.order, ["Archive", "Final pass", "Sort"]);
  assert.equal(f.commits, 1);
  assert.equal(f.placeholder, null);
  assert.equal(f.body.classList.has("rule-dragging"), false);
  assert.ok(f.cards.every((card) => !card.classList.has("dragging")));
  assert.ok(f.allAnimations.every((anim) => anim.canceled));

  // 拖动结束后紧随的合成 click 被抑制，不误触行点击；定时器清理后后续点击恢复正常
  let suppressed = false;
  f.list.addEventListener("click", () => {
    suppressed = true;
  }, { once: true });
  const clickAfterDrag = new Event("click", { cancelable: true });
  f.list.dispatchEvent(clickAfterDrag);
  assert.equal(clickAfterDrag.defaultPrevented, true);
  assert.equal(suppressed, false);
  f.flushTimers();
});

// 4. 覆盖相邻行一半即视觉交换 + 双向 4px 防抖（含 6px 卡片间距与头部标题区）
test("swaps at neighbor midpoint in both directions with 4px reverse hysteresis and gap support", () => {
  // 3 张卡片，高 100px，gap=6px，顶部非卡片区 44px
  // 卡片区相对坐标：card0=[0,100], card1=[106,206] (中线156), card2=[212,312] (中线262)
  const f = fixture({ heights: [100, 100, 100], gap: 6, headerHeight: 44, listTop: 100 });
  // card0 视口 top = 144，按下在 y=174 (dy=0 => top=0, bottom=100)
  f.start(0, "grip", 174);

  // 下拉 dy=55 => bottom=155 < 156，未过 card1 中线，不交换
  f.send("pointermove", 229);
  assert.deepEqual(f.visualOrder(), ["[SLOT]", "Archive", "Final pass"]);

  // 下拉 dy=56 => bottom=156 >= 156，恰好覆盖 card1 一半，立即交换
  f.send("pointermove", 230);
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);

  // 交换后 card1 移到 [0,100]（新中线 up=50）；立即回拉到 top=47（超过中线仅 3px < 4px），防抖拦截不回弹
  f.send("pointermove", 221); // dy=+47 => top=47
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);

  // 继续往上拉 1px 到 top=46（超过中线 4px >= 4px），放行换回第 0 位
  f.send("pointermove", 220); // dy=+46 => top=46
  assert.deepEqual(f.visualOrder(), ["[SLOT]", "Archive", "Final pass"]);

  // 再次向下回拉到刚碰中线 bottom=158（超过 156 仅 2px < 4px），反向防抖同样拦截
  f.send("pointermove", 232); // dy=+58 => bottom=158
  assert.deepEqual(f.visualOrder(), ["[SLOT]", "Archive", "Final pass"]);

  // 继续下拉到 bottom=160（超过 156 达 4px >= 4px），放行换到第 1 位
  f.send("pointermove", 234); // dy=+60 => bottom=160
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);

  // 松手一次提交
  f.send("pointerup", 234);
  assert.deepEqual(f.order, ["Archive", "Sort", "Final pass"]);
  assert.equal(f.commits, 1);
});

// 5. 兼容变高行：矮行拖过高行 & 高行拖过矮行均按目标行真实半高换位，且占位符匹配被拖行高度
test("handles variable-height rows symmetrically in both directions", () => {
  // 行高 [60, 140, 50], gap=6
  // 场景 A：矮行(60)向下拖过高行(140)
  // card0=[0,60], card1=[66,206](中线136), card2=[212,262](中线237)
  const down = fixture({ heights: [60, 140, 50], gap: 6, listTop: 100 });
  down.start(0, "grip", 120); // top=0, bottom=60
  // dy=75 => bottom=135 < 136 不换
  down.send("pointermove", 195);
  assert.deepEqual(down.visualOrder(), ["[SLOT]", "Archive", "Final pass"]);
  // 验证占位符高度严格匹配被拖卡片高度 60px（通过 WAAPI 设置）
  assert.equal(down.placeholder?.animations[0]?.keyframes[0]?.height, "60px");
  // dy=76 => bottom=136 >= 136 恰好覆盖 140px 高行的一半，交换！
  down.send("pointermove", 196);
  assert.deepEqual(down.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);
  down.send("pointerup", 196);
  assert.deepEqual(down.order, ["Archive", "Sort", "Final pass"]);

  // 场景 B：高行(140)向上拖过矮行(60)
  // 初始 card0=[0,60](中线30), card1=[66,206], card2=[212,262]
  const up = fixture({ heights: [60, 140, 50], gap: 6, listTop: 100 });
  up.start(1, "grip", 200); // top=66
  // dy=-35 => top=31 > 30 不换
  up.send("pointermove", 165);
  assert.deepEqual(up.visualOrder(), ["Sort", "[SLOT]", "Final pass"]);
  assert.equal(up.placeholder?.animations[0]?.keyframes[0]?.height, "140px");
  // dy=-36 => top=30 <= 30 恰好覆盖 60px 矮行的一半，交换！
  up.send("pointermove", 164);
  assert.deepEqual(up.visualOrder(), ["[SLOT]", "Sort", "Final pass"]);
  up.send("pointerup", 164);
  assert.deepEqual(up.order, ["Archive", "Sort", "Final pass"]);
});

// 6. 取消/恢复全覆盖：空白、越界、原位、pointercancel、lostpointercapture、重绘、window blur、Escape、Tab、resize
test("blank, out-of-bounds, self, cancel, capture loss, rerender, blur, Escape, Tab, and resize restore cleanly", () => {
  const reasons = [
    "blank",
    "out-of-bounds-top",
    "self",
    "pointercancel",
    "lostpointercapture",
    "rerender",
    "blur",
    "Escape",
    "Tab",
    "resize",
  ] as const;
  for (const reason of reasons) {
    const f = fixture({ headerHeight: 40, listTop: 140 });
    f.start(0); // card0=[180,280], card1=[280,380]
    f.send("pointermove", 330);
    assert.equal(f.captured, 7, reason);
    assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"], reason);

    if (reason === "blank") f.send("pointerup", 330, 5);
    if (reason === "out-of-bounds-top") f.send("pointerup", 150, 100); // 落在标题头区(卡片上方)
    if (reason === "self") {
      f.send("pointermove", 210);
      f.send("pointerup", 210);
    }
    if (reason === "pointercancel") f.send("pointercancel", 330);
    if (reason === "lostpointercapture") {
      f.handles[0].dispatchEvent(Object.assign(new Event(reason), { pointerId: 7 }));
    }
    if (reason === "rerender") f.cancel();
    if (reason === "blur") f.view.dispatchEvent(new Event("blur"));
    if (reason === "Escape" || reason === "Tab") {
      f.view.dispatchEvent(Object.assign(new Event("keydown"), { key: reason }));
    }
    if (reason === "resize") f.view.dispatchEvent(new Event("resize"));

    // 取消后的残留 pointerup 不产生任何提交
    f.send("pointerup", 330);
    assert.equal(f.commits, 0, reason);
    assert.equal(f.editor.backup(), null, reason);
    assert.equal(f.captured, undefined, reason);
    assert.equal(f.placeholder, null, reason);
    assert.equal(f.body.classList.has("rule-dragging"), false, reason);
    assert.ok(f.cards.every((card) => !card.classList.has("dragging")), reason);
    assert.deepEqual(f.visualOrder(), ["Sort", "Archive", "Final pass"], reason);
    assert.ok(f.allAnimations.every((anim) => anim.canceled), reason);
  }
});

// 7. 避免监听子控件 blur：window 的 blur 监听必须是冒泡阶段（capture: false）
test("window blur listener does not use capture phase so child control blur never cancels drag", () => {
  const f = fixture();
  f.start(0);
  assert.ok(f.blurCaptureFlags.length > 0);
  assert.ok(f.blurCaptureFlags.every((flag) => flag === false));
  f.send("pointermove", 330);
  assert.equal(f.captured, 7);
  f.cancel();
});

// 8. 减少动态效果模式跳过邻行滑动补间，但核心浮起/占位/换位正常
test("prefers-reduced-motion skips neighbor FLIP animations while keeping drag functional", () => {
  const f = fixture({ reducedMotion: true });
  f.start(0);
  f.send("pointermove", 330);
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass"]);
  assert.equal(f.cards[1].animations.length, 0);
  f.send("pointerup", 330);
  assert.deepEqual(f.order, ["Archive", "Sort", "Final pass"]);
});

// 9. 保留原语义：窗口边缘自动滚屏，松手即停且越界不提交
test("a held pointer beyond either edge scrolls each frame and stops on release", () => {
  for (const y of [-20, 530]) {
    const f = fixture({ heights: [300, 300, 300], listTop: -200 });
    f.start(1, "title", 200);
    f.send("pointermove", y);
    f.tick();
    const first = f.scroll;
    assert.equal(Math.sign(first), Math.sign(y));
    f.tick();
    assert.ok(Math.abs(f.scroll) > Math.abs(first));
    f.send("pointerup", y);
    const stopped = f.scroll;
    f.tick();
    assert.equal(f.scroll, stopped);
    assert.equal(f.commits, 0);
  }
});

// 10. 保留原语义：sticky 保存底栏缩减滚动区域，自动滚屏推进换位，底栏区域永不接受落点
test("sticky save controls reduce the scroll area and never accept a drop", () => {
  const f = fixture({ heights: [100, 100, 100, 100], listTop: 180, footerTop: 390 });
  // 修改点：按下位置靠近卡片底部，使下缘先越过第 2 行中线，再由滚动越过第 3 行。
  f.start(0, "title", 260);
  f.send("pointermove", 368);
  assert.deepEqual(f.visualOrder(), ["Archive", "[SLOT]", "Final pass", "Backup"]);
  f.tick();
  assert.ok(f.scroll > 0);
  // 滚屏多帧推进后应视觉换位到更后面的行
  for (let i = 0; i < 6; i++) f.tick();
  assert.equal(f.visualOrder().indexOf("[SLOT]"), 2);
  // 在 sticky 底栏之上（y >= 390）松手绝不接受落点
  f.send("pointerup", 401);
  assert.equal(f.editor.dirty, false);
  assert.equal(f.commits, 0);
});

// 11. 保留原语义：.content 滚动容器内边缘滚屏只改 container.scrollTop，不触发 window.scrollBy
test("dragging near top and bottom edges of .content scrolls container scrollTop instead of window", () => {
  const down = fixture({
    heights: [350, 350, 350],
    footerTop: 460,
    scrollableContainer: {
      initialScrollTop: 200,
      containerTop: 20,
      clientHeight: 500,
      scrollHeight: 1200,
      listOffsetTop: 80,
      useContentClass: true,
    },
  });
  down.start(0, "title", 220);
  down.send("pointermove", 435);
  down.tick();
  assert.equal(down.container!.scrollTop, 212);
  assert.equal(down.windowScrollCalls, 0);
  down.tick();
  assert.equal(down.container!.scrollTop, 224);
  down.send("pointerup", 435);
  down.tick();
  assert.equal(down.container!.scrollTop, 224);

  const up = fixture({
    heights: [350, 350, 350],
    scrollableContainer: {
      initialScrollTop: 20,
      containerTop: 20,
      clientHeight: 500,
      scrollHeight: 1200,
      listOffsetTop: 0,
      useContentClass: true,
    },
  });
  up.start(1, "title", 370);
  up.send("pointermove", 35);
  up.tick();
  assert.equal(up.container!.scrollTop, 8);
  assert.equal(up.windowScrollCalls, 0);
  up.tick();
  assert.equal(up.container!.scrollTop, 0);
  up.tick();
  assert.equal(up.container!.scrollTop, 0);
  up.send("pointerup", 35);
});

// 12. 保留原语义：无 .content 类时自动识别通用可滚动祖先容器
test("dragging inside a generic scrollable ancestor without .content class scrolls that ancestor", () => {
  const f = fixture({
    heights: [350, 350, 350],
    scrollableContainer: {
      initialScrollTop: 150,
      containerTop: 0,
      clientHeight: 500,
      scrollHeight: 1200,
      listOffsetTop: 80,
      useContentClass: false,
    },
  });
  f.start(0, "title", 220);
  f.send("pointermove", 485);
  f.tick();
  assert.equal(f.container!.scrollTop, 162);
  assert.equal(f.windowScrollCalls, 0);
  f.send("pointerup", 485);
});
