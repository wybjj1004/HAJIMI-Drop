import assert from "node:assert/strict";
import { test } from "node:test";
import { move, ProfileEditor } from "../api/profiles.ts";
import { bindRuleDrag } from "./ruleDrag.ts";

// Pointer capture keeps delivering events to the source. Model the actual hit
// separately so stale highlights and drops outside the list are observable.
function fixture(footerTop = 511) {
  const names = ["Sort", "Archive", "Final pass"];
  const json = JSON.stringify({
    id: "p",
    name: "P",
    schema_version: 1,
    rules: names.map((name) => ({ id: name, name, actions: [], conditions: [] })),
  });
  const editor = new ProfileEditor({ profiles: [["p", "P"]], path: null, json });
  const rules = editor.draft!.rules;
  const cards = names.map(() => ({
    classList: new class extends Set<string> {
      remove(name: string) {
        this.delete(name);
      }
    }(),
  }));
  const handles = cards.map((card) =>
    Object.assign(new EventTarget(), {
      closest: () => card,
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
  let captured: number | undefined;
  let scroll = 0;
  let frame: FrameRequestCallback | undefined;
  const view = Object.assign(new EventTarget(), {
    innerHeight: 511,
    scrollBy(_x: number, dy: number) {
      scroll += dy;
    },
    requestAnimationFrame(fn: FrameRequestCallback) {
      frame = fn;
      return 1;
    },
    cancelAnimationFrame() {
      frame = undefined;
    },
  });
  const list = Object.assign(new EventTarget(), {
    isConnected: true,
    ownerDocument: {
      defaultView: view,
      elementFromPoint(x: number, y: number) {
        if (x < 20 || y < 0 || y >= footerTop) return null;
        const card = cards[Math.floor((y + scroll - 180) / 100)];
        return { closest: () => card ?? null };
      },
    },
    querySelectorAll: () => cards,
    nextElementSibling: { getBoundingClientRect: () => ({ top: footerTop, height: 511 - footerTop }) },
    getBoundingClientRect: () => ({ top: -300 - scroll, bottom: 820 - scroll }),
  });
  let commits = 0;
  const cancel = bindRuleDrag(list as unknown as HTMLElement, (from, to) => {
    commits++;
    move(rules, from, to);
  });
  function pointer(type: string, y: number, x = 100, id = 7) {
    return Object.assign(new Event(type, { cancelable: true }), {
      clientX: x,
      clientY: y,
      button: 0,
      isPrimary: true,
      pointerId: id,
    });
  }
  function start(i: number, part = "title") {
    const event = pointer("pointerdown", 210 + i * 100);
    Object.defineProperty(event, "target", {
      value: {
        closest: (selector: string) => selector === ".drag-handle" && part !== "arrow" ? handles[i] : null,
      },
    });
    list.dispatchEvent(event);
    return event.defaultPrevented;
  }
  function send(type: string, y: number, x = 100, id = 7) {
    view.dispatchEvent(pointer(type, y, x, id));
  }
  return {
    editor,
    view,
    handles,
    cards,
    cancel,
    start,
    send,
    tick() {
      const fn = frame;
      frame = undefined;
      fn?.(0);
    },
    get scroll() {
      return scroll;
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

test("last hover is not a drop and arrows never start capture", () => {
  const f = fixture();
  assert.equal(f.start(0, "arrow"), false);
  assert.equal(f.captured, undefined);
  f.start(0);
  f.send("pointermove", 310);
  assert.ok(f.cards[1].classList.has("drop-here"));
  assert.equal(f.editor.dirty, false);
  f.send("pointerup", 400, 100, 99);
  assert.equal(f.captured, 7);
  f.send("pointerup", 410);
  assert.deepEqual(f.order, ["Archive", "Final pass", "Sort"]);
  assert.equal(f.cards[1].classList.size, 0);
});

test("blank space, own card, cancellation, capture loss, rerender, blur and Escape leave no draft", () => {
  for (const reason of ["blank", "self", "pointercancel", "lostpointercapture", "rerender", "blur", "Escape"]) {
    const f = fixture();
    f.start(0);
    f.send("pointermove", 330);
    assert.equal(f.captured, 7, reason);
    assert.ok(f.cards[1].classList.has("drop-here"), reason);
    if (reason === "blank") f.send("pointerup", 310, 5);
    if (reason === "self") f.send("pointerup", 210);
    if (reason === "pointercancel") f.send("pointercancel", 310);
    if (reason === "lostpointercapture") {
      f.handles[0].dispatchEvent(Object.assign(new Event(reason), { pointerId: 7 }));
    }
    if (reason === "rerender") f.cancel();
    if (reason === "blur") f.view.dispatchEvent(new Event(reason));
    if (reason === "Escape") f.view.dispatchEvent(Object.assign(new Event("keydown"), { key: reason }));
    f.send("pointerup", 330);
    assert.equal(f.commits, 0, reason);
    assert.equal(f.editor.backup(), null, reason);
    assert.equal(f.captured, undefined, reason);
    assert.ok(f.cards.every((card) => !card.classList.size), reason);
  }
});

test("a held pointer beyond either edge scrolls each frame and stops on release", () => {
  for (const y of [-20, 530]) {
    const f = fixture();
    f.start(1);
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

test("sticky save controls reduce the scroll area and never accept a drop", () => {
  const f = fixture(390);
  f.start(0);
  f.send("pointermove", 368);
  assert.ok(f.cards[1].classList.has("drop-here"));
  f.tick();
  assert.ok(f.scroll > 0);
  assert.ok(f.cards[2].classList.has("drop-here"));
  f.send("pointerup", 401);
  assert.equal(f.editor.dirty, false);
});

function containerFixture(options: {
  initialScrollTop?: number;
  containerTop?: number;
  clientHeight?: number;
  scrollHeight?: number;
  footerTop?: number;
  listOffsetTop?: number;
  useContentClass?: boolean;
} = {}) {
  const names = ["Sort", "Archive", "Final pass"];
  const json = JSON.stringify({
    id: "p",
    name: "P",
    schema_version: 1,
    rules: names.map((name) => ({ id: name, name, actions: [], conditions: [] })),
  });
  const editor = new ProfileEditor({ profiles: [["p", "P"]], path: null, json });
  const rules = editor.draft!.rules;
  const containerTop = options.containerTop ?? 0;
  const clientHeight = options.clientHeight ?? 500;
  const scrollHeight = options.scrollHeight ?? 1200;
  const footerTop = options.footerTop ?? (containerTop + clientHeight);
  const listOffsetTop = options.listOffsetTop ?? 80;
  const useContentClass = options.useContentClass ?? true;
  const container = {
    scrollTop: options.initialScrollTop ?? 200,
    clientHeight,
    scrollHeight,
    parentElement: null as unknown,
    getBoundingClientRect: () => ({ top: containerTop, bottom: containerTop + clientHeight }),
  };
  const cards = names.map(() => ({
    classList: new class extends Set<string> {
      remove(name: string) {
        this.delete(name);
      }
    }(),
  }));
  let captured: number | undefined;
  const handles = cards.map((card) =>
    Object.assign(new EventTarget(), {
      closest: () => card,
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
  let windowScrollCalls = 0;
  let frame: FrameRequestCallback | undefined;
  const view = Object.assign(new EventTarget(), {
    innerHeight: containerTop + clientHeight,
    getComputedStyle: () => ({ overflowY: "auto" }),
    scrollBy() {
      windowScrollCalls++;
    },
    requestAnimationFrame(fn: FrameRequestCallback) {
      frame = fn;
      return 1;
    },
    cancelAnimationFrame() {
      frame = undefined;
    },
  });
  const list = Object.assign(new EventTarget(), {
    isConnected: true,
    parentElement: container,
    closest: (selector: string) => (useContentClass && selector === ".content" ? container : null),
    ownerDocument: {
      defaultView: view,
      elementFromPoint(x: number, y: number) {
        if (x < 20 || y < containerTop || y >= footerTop) return null;
        const card = cards[Math.floor((y + container.scrollTop - 200) / 100)];
        return { closest: () => card ?? null };
      },
    },
    querySelectorAll: () => cards,
    nextElementSibling: {
      getBoundingClientRect: () => ({ top: footerTop, height: Math.max(0, containerTop + clientHeight - footerTop) }),
    },
    getBoundingClientRect: () => ({
      top: containerTop + listOffsetTop - container.scrollTop,
      bottom: containerTop + listOffsetTop + 1070 - container.scrollTop,
    }),
  });
  const cancel = bindRuleDrag(list as unknown as HTMLElement, (from, to) => {
    move(rules, from, to);
  });
  function pointer(type: string, y: number, x = 100, id = 9) {
    return Object.assign(new Event(type, { cancelable: true }), {
      clientX: x,
      clientY: y,
      button: 0,
      isPrimary: true,
      pointerId: id,
    });
  }
  function start(i: number) {
    const event = pointer("pointerdown", 220 + i * 100);
    Object.defineProperty(event, "target", {
      value: {
        closest: (selector: string) => (selector === ".drag-handle" ? handles[i] : null),
      },
    });
    list.dispatchEvent(event);
  }
  function send(type: string, y: number, x = 100) {
    view.dispatchEvent(pointer(type, y, x));
  }
  return {
    container,
    cards,
    cancel,
    start,
    send,
    tick() {
      const fn = frame;
      frame = undefined;
      fn?.(0);
    },
    get windowScrollCalls() {
      return windowScrollCalls;
    },
  };
}

test("dragging near top and bottom edges of .content scrolls container scrollTop instead of window", () => {
  // Bottom edge (respecting sticky save bar) scrolls .content down
  const down = containerFixture({ initialScrollTop: 200, containerTop: 20, clientHeight: 500, footerTop: 460 });
  down.start(0);
  down.send("pointermove", 435);
  down.tick();
  assert.equal(down.container.scrollTop, 212);
  assert.equal(down.windowScrollCalls, 0);
  down.tick();
  assert.equal(down.container.scrollTop, 224);
  down.send("pointerup", 435);
  down.tick();
  assert.equal(down.container.scrollTop, 224);

  // Top edge scrolls .content up and clamps at 0
  const up = containerFixture({ initialScrollTop: 20, containerTop: 20, clientHeight: 500, listOffsetTop: 0 });
  up.start(1);
  up.send("pointermove", 35);
  up.tick();
  assert.equal(up.container.scrollTop, 8);
  assert.equal(up.windowScrollCalls, 0);
  up.tick();
  assert.equal(up.container.scrollTop, 0);
  up.tick();
  assert.equal(up.container.scrollTop, 0);
  up.send("pointerup", 35);
});

test("dragging inside a generic scrollable ancestor without .content class scrolls that ancestor", () => {
  const f = containerFixture({ initialScrollTop: 150, useContentClass: false });
  f.start(0);
  f.send("pointermove", 485);
  f.tick();
  assert.equal(f.container.scrollTop, 162);
  assert.equal(f.windowScrollCalls, 0);
  f.send("pointerup", 485);
});
