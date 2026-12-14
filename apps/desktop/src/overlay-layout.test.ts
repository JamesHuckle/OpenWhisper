import { describe, expect, it } from "vitest";
import {
  API_KEY_BUBBLE_STACK_HEIGHT,
  API_KEY_BUBBLE_WIDTH,
  EXPANDED_HEIGHT,
  EXPANDED_WIDTH,
  WINDOW_BOTTOM_PADDING,
  type WindowLayout,
  createWindowLayoutQueue,
  getOverlayLayout,
  isOverlayVisible,
} from "./overlay-layout";

describe("overlay window size", () => {
  it("reserves the fixed expanded pill footprint", () => {
    expect(getOverlayLayout({ apiKeyBubbleVisible: false })).toEqual({
      width: EXPANDED_WIDTH,
      height: EXPANDED_HEIGHT + WINDOW_BOTTOM_PADDING,
    });
  });

  it("makes room for the onboarding bubble", () => {
    expect(getOverlayLayout({ apiKeyBubbleVisible: true })).toEqual({
      width: API_KEY_BUBBLE_WIDTH,
      height: EXPANDED_HEIGHT + API_KEY_BUBBLE_STACK_HEIGHT + WINDOW_BOTTOM_PADDING,
    });
  });

  it("widens only for an inline notice and keeps the pinned bottom edge", () => {
    const pill = getOverlayLayout({ apiKeyBubbleVisible: false });
    const notice = getOverlayLayout({ noticeWidth: 131.4, apiKeyBubbleVisible: false });

    expect(notice).toEqual({ ...pill, width: 132 });
  });

  it("fits the open menu or the onboarding bubble above the pill, whichever is larger", () => {
    const withMenu = (menuHeight: number) =>
      getOverlayLayout({ apiKeyBubbleVisible: true, menuSize: { width: 240.2, height: menuHeight } });

    expect(withMenu(10)).toEqual({ width: 241, height: 72 });
    expect(withMenu(100.5)).toEqual({ width: 241, height: 141 });
  });
});

describe("overlay visibility", () => {
  const hiddenIdle = {
    showIdlePill: false,
    idle: true,
    menuOpen: false,
    manualReveal: false,
    noticeShowing: false,
  };

  it("hides the idle pill completely when the user turns it off", () => {
    expect(isOverlayVisible(hiddenIdle)).toBe(false);
    expect(isOverlayVisible({ ...hiddenIdle, showIdlePill: true })).toBe(true);
  });

  it("still shows a hidden pill while dictating, in the menu, after a notice or a tray reveal", () => {
    expect(isOverlayVisible({ ...hiddenIdle, idle: false })).toBe(true);
    expect(isOverlayVisible({ ...hiddenIdle, menuOpen: true })).toBe(true);
    expect(isOverlayVisible({ ...hiddenIdle, noticeShowing: true })).toBe(true);
    expect(isOverlayVisible({ ...hiddenIdle, manualReveal: true })).toBe(true);
  });
});

describe("window layout queue", () => {
  const shown: WindowLayout = { width: 92, height: 28, devicePixelRatio: 2, visible: true };
  const withMenu: WindowLayout = { width: 200, height: 180, devicePixelRatio: 2.28, visible: true };

  function recordingNative(failFirst = 0) {
    const calls: WindowLayout[] = [];
    let failuresLeft = failFirst;
    const applyNative = async (layout: WindowLayout) => {
      calls.push(layout);
      if (failuresLeft > 0) {
        failuresLeft -= 1;
        throw new Error("Initial overlay placement did not settle");
      }
    };
    return { calls, applyNative };
  }

  it("skips a request matching the newest one unless forced", async () => {
    const native = recordingNative();
    const queue = createWindowLayoutQueue(native.applyNative);

    await queue.apply(shown);
    await queue.apply({ ...shown });
    expect(native.calls).toHaveLength(1);

    await queue.apply({ ...shown }, true);
    expect(native.calls).toHaveLength(2);
    expect(queue.newestRequested()).toEqual(shown);

    // A Windows text-size change alters only the ratio; the window must resize.
    await queue.apply({ ...shown, devicePixelRatio: 2.28 });
    expect(native.calls.at(-1)).toEqual({ ...shown, devicePixelRatio: 2.28 });
  });

  it("retries the same layout after the native side rejected it", async () => {
    const native = recordingNative(1);
    const queue = createWindowLayoutQueue(native.applyNative);

    await expect(queue.apply(shown)).rejects.toThrow("did not settle");
    await queue.apply({ ...shown });
    expect(native.calls).toEqual([shown, shown]);

    await queue.apply({ ...shown });
    expect(native.calls).toHaveLength(2);
  });

  it("keeps a newer queued layout when an older one fails", async () => {
    const native = recordingNative(1);
    const queue = createWindowLayoutQueue(native.applyNative);

    const first = queue.apply(shown);
    const second = queue.apply(withMenu);
    await expect(first).rejects.toThrow("did not settle");
    await second;
    expect(native.calls).toEqual([shown, withMenu]);

    await queue.apply({ ...withMenu });
    expect(native.calls).toHaveLength(2);
    expect(queue.newestRequested()).toEqual(withMenu);
  });

  it("sends layouts one at a time in the order they were asked for", async () => {
    const order: string[] = [];
    let releaseFirst!: () => void;
    let firstStarted!: () => void;
    const started = new Promise<void>((resolve) => (firstStarted = resolve));
    const queue = createWindowLayoutQueue(async (layout) => {
      order.push(`start ${layout.width}@${layout.devicePixelRatio}`);
      if (layout === shown) {
        firstStarted();
        await new Promise<void>((resolve) => (releaseFirst = resolve));
      }
      order.push(`end ${layout.width}`);
    });

    const first = queue.apply(shown);
    const second = queue.apply(withMenu);
    await started;
    releaseFirst();
    await Promise.all([first, second]);
    // Each layout reaches the native side with the ratio it was measured at.
    expect(order).toEqual(["start 92@2", "end 92", "start 200@2.28", "end 200"]);
  });
});
