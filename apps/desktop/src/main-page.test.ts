// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_TRANSCRIPTION_MODEL, LIVE_TRANSCRIPTION_MODEL } from "./models";
import { PCM_FLUSHED } from "./pcm-capture";
import { relaunch } from "@tauri-apps/plugin-process";
import { check } from "@tauri-apps/plugin-updater";

// Renders the real menu page (main.ts) headless with the Tauri bridge faked:
// the recent recording cards it draws, the pill's settings arrow while a
// dictation runs, the microphone choices, hover, the Dictionary's target
// program, model saves and failure notices.
const recordings = [
  {
    id: "rec-1",
    createdAtMs: Date.UTC(2026, 10, 26, 6, 0),
    name: "Morning note",
    source: "microphone",
    mimeType: "audio/wav",
    fileName: "rec-1.wav",
    status: "transcribed",
    bytes: 3 * 1024 * 1024,
    transcript: "  Buy milk and call Sam.  ",
    error: "",
  },
  {
    id: "rec-2",
    createdAtMs: Date.UTC(2026, 10, 25, 18, 30),
    name: "Imported <b>call</b>",
    source: "import",
    mimeType: "audio/mpeg",
    fileName: "rec-2.mp3",
    status: "failed",
    bytes: 200,
    transcript: "   ",
    error: "network",
  },
];
let listed: typeof recordings = recordings;
// The settings the fake app has saved; app_save_settings changes them.
let savedSettings = {
  hasOpenaiApiKey: true,
  openaiApiKeyPreview: "sk-...abcd" as string | null,
  transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL,
  transcriptionPrompt: "",
  refineEnabled: false,
  refinePrompt: "",
  showIdlePill: true,
  holdToTalk: true,
};
let holdTranscription = false;
// Dictations get a session, so a recording runs until it is stopped.
let dictating = false;

// Set while the final paste waits, so a test can finish it.
let finishPaste: (() => void) | null = null;
let holdPaste = false;

const invoke = vi.hoisted(() => vi.fn());
// The page's event listeners, by event name, so a test can push app events.
const listeners = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return () => {};
  }),
}));
vi.mock("@tauri-apps/plugin-autostart", () => ({ enable: vi.fn(), isEnabled: vi.fn() }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("@tauri-apps/plugin-updater", () => ({ check: vi.fn() }));

// The commands the page sent while it loaded.
let startupCommands: string[] = [];

// How the fake app answers each command; a test may override some, and the
// next test starts from this again.
async function answerLikeTheApp(command: string, args?: Record<string, unknown>) {
  if (command === "recording_list") return listed;
  if (command === "app_get_settings") return savedSettings;
  if (command === "app_save_settings") return (savedSettings = { ...savedSettings, ...(args?.change as object) });
  if (command === "get_foreground_app") return null;
  if (dictating && command === "recording_begin") return "rec-live";
  if (dictating && command === "worker_start_session") return { session_id: "session-live" };
  if (holdTranscription && command === "worker_start_session") return new Promise(() => {});
  if (holdPaste && command === "insert_final_text") {
    return new Promise((resolve) => (finishPaste = () => resolve({ outcome: "pasted" })));
  }
  return undefined;
}

// The fake microphone's track; "ended" unplugs it.
const micTrack = Object.assign(new EventTarget(), { stop() {} });
const settled = () => new Promise((resolve) => setTimeout(resolve, 20));
const page = () =>
  (
    window as unknown as {
      __openWhisperTest: {
        openMenu: () => Promise<void>;
        collapseOverlay: () => Promise<void>;
        checkForUpdates: () => Promise<void>;
      };
    }
  ).__openWhisperTest;
const cards = () => document.getElementById("recent-recordings")!;
const widget = () => document.getElementById("widget")!;
const menuShown = () => !document.getElementById("mic-menu")!.classList.contains("hidden");
const commandCalls = (command: string) => invoke.mock.calls.filter(([name]) => name === command);
// Holds every recording_list reply until the test sends it.
function holdListReplies() {
  const replies: ((list: typeof recordings) => void)[] = [];
  invoke.mockImplementation((command: string, args?: Record<string, unknown>) =>
    command === "recording_list" ? new Promise((reply) => replies.push(reply)) : answerLikeTheApp(command, args),
  );
  return replies;
}
const cardIds = () => [...cards().querySelectorAll<HTMLElement>(".recording-card")].map((card) => card.dataset.recordingId);
const when = (ms: number) =>
  new Date(ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });

// Tag, sorted attributes and text of every node, one per line; whitespace-only
// text between elements is not drawn, so it is left out.
function tree(node: Node, depth = 0): string[] {
  const pad = "  ".repeat(depth);
  if (node.nodeType === Node.TEXT_NODE) {
    const text = node.textContent!.trim();
    return text ? [`${pad}"${text}"`] : [];
  }
  const element = node as Element;
  const attributes = [...element.attributes]
    .map((attribute) => `${attribute.name}="${attribute.value}"`)
    .sort()
    .join(" ");
  const hidden = element instanceof HTMLElement && element.hidden ? " (hidden)" : "";
  const disabled = element instanceof HTMLButtonElement && element.disabled ? " (disabled)" : "";
  return [
    `${pad}<${element.tagName.toLowerCase()}${attributes ? ` ${attributes}` : ""}>${hidden}${disabled}`,
    ...[...element.childNodes].flatMap((child) => tree(child, depth + 1)),
  ];
}

async function openMenuWith(list: typeof recordings) {
  listed = list;
  await page().openMenu();
  await settled();
}

// Closes the menu and ends any dictation: a recording stops on the first
// click and its transcription cancels on the second.
async function returnToIdle() {
  await page().collapseOverlay();
  for (let click = 0; click < 2 && widget().dataset.state !== "idle"; click++) {
    widget().click();
    await settled();
  }
  expect([widget().dataset.state, menuShown()]).toEqual(["idle", false]);
}

// A native button clicks itself on Enter or Space unless the key is cancelled.
function pressKey(button: HTMLElement, key: string, repeat = false) {
  const press = new KeyboardEvent("keydown", { key, repeat, bubbles: true, cancelable: true });
  if (button.dispatchEvent(press) && button instanceof HTMLButtonElement) button.click();
}

// Runs the page from its start, as a newly started app does.
async function loadPage() {
  vi.resetModules();
  document.body.innerHTML = '<div id="app"></div>';
  await import("./main");
  await settled();
}

// Transcribing: a recording stopped by a click on the pill, waiting for its result.
async function startDictation(state: "recording" | "transcribing") {
  document.getElementById("btn-mic")!.click();
  await settled();
  if (state === "transcribing") {
    widget().click();
    await settled();
  }
  expect(widget().dataset.state).toBe(state);
}

beforeAll(async () => {
  // Microphone capture, faked so a recording can start.
  const audioNode = () => ({ connect: vi.fn(), disconnect: vi.fn() });
  class FakeAudioContext {
    state = "suspended";
    sampleRate = 24000;
    audioWorklet = { addModule: async () => {} };
    destination = audioNode();
    resume = async () => void (this.state = "running");
    suspend = async () => void (this.state = "suspended");
    close = async () => void (this.state = "closed");
    createMediaStreamSource = () => ({ ...audioNode(), context: this });
    createAnalyser = () => ({ ...audioNode(), fftSize: 2048, frequencyBinCount: 1024, getByteTimeDomainData() {} });
    createGain = () => ({ ...audioNode(), gain: { value: 1 } });
  }
  class FakeAudioWorkletNode {
    port = {
      onmessage: null as ((event: { data: string }) => void) | null,
      postMessage() {
        this.onmessage?.({ data: PCM_FLUSHED });
      },
    };
    connect = vi.fn();
    disconnect = vi.fn();
  }
  vi.stubGlobal("AudioContext", FakeAudioContext);
  vi.stubGlobal("AudioWorkletNode", FakeAudioWorkletNode);
  Object.defineProperty(navigator, "mediaDevices", {
    value: Object.assign(new EventTarget(), {
      getUserMedia: vi.fn(async () => ({ getTracks: () => [micTrack], getAudioTracks: () => [micTrack] })),
      enumerateDevices: vi.fn(async () => []),
    }),
  });
  invoke.mockImplementation(answerLikeTheApp);
  await loadPage();
  startupCommands = invoke.mock.calls.map(([command]) => command);
});

beforeEach(() => {
  invoke.mockClear();
  invoke.mockImplementation(answerLikeTheApp);
});

describe("recent recording cards", () => {
  it("draws a transcript card and a Transcribe card with their classes and labels", async () => {
    await openMenuWith(recordings);

    expect(tree(cards()).join("\n")).toBe(
      [
        '<div class="recent-recordings" id="recent-recordings">',
        '  <div class="recording-card" data-recording-id="rec-1">',
        '    <button class="recording-row" title="Open raw audio" type="button">',
        '      <span class="recording-row-main">',
        '        "Morning note"',
        '      <span class="recording-row-meta">',
        `        "${when(recordings[0].createdAtMs)} | 3.0 MB | transcribed"`,
        '    <div class="recording-transcript" data-clamped="false" data-expanded="false">',
        '      <div class="recording-transcript-surface">',
        '        <div class="recording-transcript-text" id="recording-transcript-rec-1">',
        '          "Buy milk and call Sam."',
        '        <button aria-label="Copy transcript for Morning note" class="recording-copy" title="Copy transcript" type="button">',
        '          <svg aria-hidden="true" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.7" stroke="currentColor" viewBox="0 0 24 24">',
        '            <rect height="11" rx="2.4" width="11" x="9" y="9">',
        '            <path d="M6 15H5.4A1.6 1.6 0 0 1 4 13.4V5.4A1.6 1.6 0 0 1 5.4 4h8A1.6 1.6 0 0 1 15 5.4V6">',
        '      <button aria-controls="recording-transcript-rec-1" aria-expanded="false" class="recording-transcript-toggle" hidden="" title="Show full transcript" type="button"> (hidden)',
        '        <span class="recording-transcript-toggle-label">',
        '          "Show more"',
        '        <svg aria-hidden="true" class="recording-transcript-chevron" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" stroke="currentColor" viewBox="0 0 24 24">',
        '          <path d="M7.5 10.5 12 15 16.5 10.5">',
        '  <div class="recording-card" data-recording-id="rec-2">',
        '    <button class="recording-row" title="Open raw audio" type="button">',
        '      <span class="recording-row-main">',
        '        "Imported <b>call</b>"',
        '      <span class="recording-row-meta">',
        `        "${when(recordings[1].createdAtMs)} | 1 KB | failed"`,
        '    <button aria-label="Transcribe Imported <b>call</b>" class="recording-transcribe" title="Transcribe Imported <b>call</b>" type="button">',
        '      "Transcribe"',
      ].join("\n"),
    );
  });

  it("draws every recording the app returns, in its order, with its full transcript", async () => {
    const newest = Array.from({ length: 30 }, (_, index) => 30 - index).map((index) => ({
      ...recordings[0],
      id: `rec-${index}`,
      name: `Note ${index}`,
      transcript: `The whole transcript of note ${index}, every word.`,
    }));
    await openMenuWith(newest);

    expect([...cards().querySelectorAll(".recording-transcript-text")].map((text) => text.textContent)).toEqual(
      newest.map((recording) => recording.transcript),
    );
  });

  it("keeps the list scrolled where it was when the cards are redrawn", async () => {
    await openMenuWith(recordings);
    cards().scrollTop = 120;
    // Emptying the list resets its scroll in a browser; jsdom does not lay out, so do it here.
    const replaceChildren = vi.spyOn(cards(), "replaceChildren").mockImplementation(function (this: Element) {
      this.innerHTML = "";
      this.scrollTop = 0;
    });
    await openMenuWith(recordings);
    replaceChildren.mockRestore();

    expect(cards().scrollTop).toBe(120);
  });

  it("shows a recording just under 1 MB as 1.0 MB, not 1024 KB", async () => {
    await openMenuWith([{ ...recordings[0], bytes: 1024 * 1024 - 1 }]);

    expect(cards().querySelector(".recording-row-meta")!.textContent).toContain("| 1.0 MB |");
  });

  it("shows the empty message when there are no recordings", async () => {
    await openMenuWith([]);

    expect(tree(cards()).join("\n")).toBe(
      [
        '<div class="recent-recordings" id="recent-recordings">',
        '  <div class="recordings-empty">',
        '    "No saved recordings yet"',
      ].join("\n"),
    );
  });

  it("opens the audio, copies the trimmed transcript and starts a transcription", async () => {
    await openMenuWith(recordings);
    const [first, second] = cards().querySelectorAll(".recording-card");

    first.querySelector<HTMLButtonElement>(".recording-row")!.click();
    first.querySelector<HTMLButtonElement>(".recording-copy")!.click();
    second.querySelector<HTMLButtonElement>(".recording-transcribe")!.click();
    await settled();

    expect(invoke).toHaveBeenCalledWith("recording_open", { recordingId: "rec-1" });
    expect(invoke).toHaveBeenCalledWith("copy_to_clipboard", { text: "Buy milk and call Sam." });
    expect(JSON.stringify(invoke.mock.calls)).toContain('"recordingId":"rec-2"');
  });

  it("offers Show more only for a clamped transcript and toggles it", async () => {
    const scrollHeight = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(60);
    await openMenuWith(recordings);
    scrollHeight.mockRestore();
    const panel = cards().querySelector<HTMLElement>(".recording-transcript")!;
    const toggle = panel.querySelector<HTMLButtonElement>(".recording-transcript-toggle")!;
    const label = toggle.querySelector(".recording-transcript-toggle-label")!;

    expect(panel.dataset.clamped).toBe("true");
    expect(toggle.hidden).toBe(false);

    toggle.click();
    expect([panel.dataset.expanded, toggle.getAttribute("aria-expanded"), label.textContent, toggle.title]).toEqual([
      "true",
      "true",
      "Show less",
      "Collapse transcript",
    ]);

    toggle.click();
    expect([panel.dataset.expanded, toggle.getAttribute("aria-expanded"), label.textContent, toggle.title]).toEqual([
      "false",
      "false",
      "Show more",
      "Show full transcript",
    ]);
  });

  it("measures every transcript preview, then sends the window one layout per redraw", async () => {
    const fourLong = [4, 3, 2, 1].map((index) => ({
      ...recordings[0],
      id: `rec-${index}`,
      transcript: `A transcript of note ${index} long enough to need Show more.`,
    }));
    const scrollHeight = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(60);
    await openMenuWith(fourLong);
    // A redraw while the menu stays open: the open menu's own layout is
    // unchanged, so every layout request left comes from the redraw.
    invoke.mockClear();
    await openMenuWith(fourLong);
    scrollHeight.mockRestore();

    const toggles = [...cards().querySelectorAll<HTMLButtonElement>(".recording-transcript-toggle")];
    expect(toggles.map((toggle) => toggle.hidden)).toEqual([false, false, false, false]);
    expect(commandCalls("overlay_apply_layout")).toHaveLength(1);

    // Show more still sends its own layout.
    toggles[0].click();
    await settled();
    expect(commandCalls("overlay_apply_layout")).toHaveLength(2);
  });

  it("keeps an expanded transcript and its focused toggle through two redraws in one frame", async () => {
    // Its own id, so the transcript it leaves expanded starts no other test expanded.
    const note = [{ ...recordings[0], id: "rec-redrawn" }];
    const scrollHeight = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(60);
    await openMenuWith(note);
    scrollHeight.mockRestore();
    const toggle = () => cards().querySelector<HTMLButtonElement>(".recording-transcript-toggle")!;
    toggle().click();
    toggle().focus();
    // The second list is drawn before the first redraw has measured its cards.
    await page().openMenu();
    await openMenuWith(note);

    expect([toggle().getAttribute("aria-expanded"), toggle().hidden, document.activeElement]).toEqual([
      "true",
      false,
      toggle(),
    ]);
  });

  it("keeps the newer cards when an older list reply arrives last", async () => {
    const replies = holdListReplies();
    await page().openMenu();
    await page().openMenu();
    replies[1]([recordings[1]]);
    await settled();
    replies[0]([recordings[0]]);
    await settled();

    expect(cardIds()).toEqual(["rec-2"]);
  });

  it("draws nothing from a list reply that arrives after the menu closed", async () => {
    await openMenuWith([]);
    const replies = holdListReplies();
    await page().openMenu();
    await page().collapseOverlay();
    replies[0](recordings);
    await settled();

    expect(cardIds()).toEqual([]);
  });

  it("disables Transcribe while a recording is transcribing", async () => {
    // Saved audio stays transcribing while the app has not answered.
    holdTranscription = true;
    await openMenuWith(recordings);
    cards().querySelector<HTMLButtonElement>(".recording-transcribe")!.click();
    await settled();
    await openMenuWith(recordings);

    expect(cards().querySelector<HTMLButtonElement>(".recording-transcribe")!.disabled).toBe(true);
  });
});

describe("settings arrow on the pill", () => {
  const arrow = () => document.getElementById("btn-dropdown")!;
  const activations = {
    click: () => arrow().click(),
    Enter: () => pressKey(arrow(), "Enter"),
    Space: () => pressKey(arrow(), " "),
    "held Enter": () => pressKey(arrow(), "Enter", true),
  };

  beforeEach(async () => {
    holdTranscription = false;
    dictating = true;
    await returnToIdle();
  });

  for (const state of ["recording", "transcribing"] as const) {
    for (const [input, activate] of Object.entries(activations)) {
      it(`opens the menu on ${input} while ${state} and lets the dictation run`, async () => {
        await startDictation(state);

        activate();
        await settled();

        expect([widget().dataset.state, menuShown()]).toEqual([state, true]);
      });
    }

    it(`keeps the dictation through a held Enter or Space on the pill while ${state}`, async () => {
      await startDictation(state);

      for (const key of ["Enter", " "]) pressKey(widget(), key, true);
      await settled();
      expect(widget().dataset.state).toBe(state);

      pressKey(widget(), " ");
      await settled();
      expect(widget().dataset.state).toBe(state === "recording" ? "transcribing" : "idle");
    });

    it(`still ends the dictation on a click elsewhere on the pill while ${state}`, async () => {
      await startDictation(state);

      widget().click();
      await settled();

      expect([widget().dataset.state, menuShown()]).toEqual([state === "recording" ? "transcribing" : "idle", false]);
    });

    it(`closes the open menu and ends the dictation on Stop while ${state}`, async () => {
      await startDictation(state);
      arrow().click();
      await settled();

      document.getElementById("btn-stop")!.click();
      await settled();

      expect([widget().dataset.state, menuShown()]).toEqual([state === "recording" ? "transcribing" : "idle", false]);
    });

    it(`closes the open menu from the arrow and lets the dictation run while ${state}`, async () => {
      await startDictation(state);
      arrow().click();
      await settled();

      arrow().click();
      await settled();

      expect([widget().dataset.state, menuShown()]).toEqual([state, false]);
    });
  }

  it("enables Transcribe again when a dictation ends after its list redrew during the paste", async () => {
    await startDictation("recording");
    listed = recordings;
    const scrollHeight = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(60);
    arrow().click();
    await settled();
    scrollHeight.mockRestore();
    const toggle = () => cards().querySelector<HTMLButtonElement>(".recording-transcript-toggle")!;
    toggle().click();
    toggle().focus();
    // Enter on the pill stops the recording and keeps the menu open.
    widget().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await settled();
    holdPaste = true;
    invoke.mockClear();
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "final", text: "Hello" } },
    });
    await settled();
    const transcribe = () => cards().querySelector<HTMLButtonElement>(".recording-transcribe")!;
    expect([widget().dataset.state, transcribe().disabled]).toEqual(["transcribing", true]);

    finishPaste!();
    holdPaste = false;
    await settled();

    expect([widget().dataset.state, menuShown(), transcribe().disabled]).toEqual(["idle", true, false]);
    // Only the saved transcript asked for the list; the expanded card kept its state.
    expect(commandCalls("recording_list")).toHaveLength(1);
    expect([toggle().getAttribute("aria-expanded"), document.activeElement]).toEqual(["true", toggle()]);
  });

  it("says so and transcribes what was heard when the microphone is unplugged", async () => {
    // Bug: the pill kept recording silence with no message.
    await startDictation("recording");

    micTrack.dispatchEvent(new Event("ended"));
    await settled();

    expect([widget().dataset.state, commandCalls("worker_finalize_session_audio").length]).toEqual(["transcribing", 1]);
    expect(document.getElementById("toast")!.textContent).toContain("Recording stopped early");
  });

  it("asks for no list while the menu is closed, and shows the new recording when it opens", async () => {
    listed = [];
    invoke.mockClear();
    await startDictation("transcribing");
    widget().click();
    await settled();
    expect([widget().dataset.state, commandCalls("recording_finish").length, commandCalls("recording_list")]).toEqual([
      "idle",
      1,
      [],
    ]);

    await openMenuWith([recordings[1]]);
    expect([commandCalls("recording_list").length, cardIds()]).toEqual([1, ["rec-2"]]);
  });

  it("asks for the list again when a dictation ends after the list for its saved transcript failed", async () => {
    await startDictation("recording");
    const live = { ...recordings[0], id: "rec-live", name: "Live note", status: "recording", transcript: "" };
    listed = [live];
    arrow().click();
    await settled();
    widget().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await settled();
    holdPaste = true;
    listed = [{ ...live, status: "transcribed", transcript: "Hello" }];
    let listFailures = 1;
    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === "recording_list" && listFailures-- > 0 ? Promise.reject("busy") : answerLikeTheApp(command, args),
    );
    invoke.mockClear();
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "final", text: "Hello" } },
    });
    await settled();
    finishPaste!();
    holdPaste = false;
    await settled();

    // The stale card's Transcribe is not turned back on; the retried list replaces it.
    expect([widget().dataset.state, commandCalls("recording_list").length]).toEqual(["idle", 2]);
    expect(cards().querySelector(".recording-transcribe")).toBeNull();
  });

  it.each([
    ["draws the list still coming when a dictation ends", false, 1],
    ["asks once more when the list still coming at the end of a dictation fails", true, 2],
  ])("%s", async (_name, listFails, listRequests) => {
    await startDictation("recording");
    const live = { ...recordings[0], id: "rec-live", name: "Live note", status: "recording", transcript: "" };
    listed = [live];
    arrow().click();
    await settled();
    widget().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await settled();
    holdPaste = true;
    listed = [{ ...live, status: "failed", error: "Network" }];
    let replyToFirstList!: () => void;
    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === "recording_list" && !replyToFirstList
        ? new Promise((resolve, reject) => (replyToFirstList = () => (listFails ? reject("busy") : resolve(listed))))
        : answerLikeTheApp(command, args),
    );
    invoke.mockClear();
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "final", text: "Hello" } },
    });
    await settled();
    finishPaste!();
    holdPaste = false;
    await settled();
    expect([widget().dataset.state, commandCalls("recording_list").length]).toEqual(["idle", 1]);

    replyToFirstList();
    await settled();
    const transcribe = cards().querySelector<HTMLButtonElement>(".recording-transcribe")!;
    expect([commandCalls("recording_list").length, transcribe.disabled]).toEqual([listRequests, false]);
  });
});

describe("pill and menu behaviour once guarded by source text checks", () => {
  beforeEach(async () => {
    holdTranscription = false;
    dictating = true;
    await returnToIdle();
  });

  it("expands and collapses the pill on hover without resizing the native window", async () => {
    // Hover only changes the CSS pill inside the window. A window layout that
    // read hover state would resize and move the window under the cursor, so
    // the pill would jump and flicker between hover and leave.
    // Collapsing above sent the window its layout; only hover follows.
    expect(widget().dataset.expanded).toBe("false");
    invoke.mockClear();

    widget().dispatchEvent(new PointerEvent("pointerenter"));
    await vi.waitFor(() => expect(widget().dataset.expanded).toBe("true"));
    widget().dispatchEvent(new PointerEvent("pointerleave"));
    await vi.waitFor(() => expect(widget().dataset.expanded).toBe("false"));
    // The idle layout itself may still arrive late on a slow machine (it is
    // sent a moment after the page turns idle); it does not move the window.
    const resizes = commandCalls("overlay_apply_layout").filter(
      ([, layout]) => !(layout?.width === 92 && layout?.height === 28),
    );
    expect(resizes).toEqual([]);

    // The spy sees layouts: opening the menu does change the window.
    await page().openMenu();
    expect(commandCalls("overlay_apply_layout").length).toBeGreaterThan(0);
  });

  it("opens the settings menu from the tray's Settings item and closes it for a plain reveal", async () => {
    const settingsMenu = document.getElementById("mic-menu")!;
    const reveal = (openSettings: boolean) =>
      listeners.get("overlay-revealed")!({ payload: { focused: true, openSettings } });

    // Five in a row: each Settings click leaves the menu open.
    for (let click = 0; click < 5; click++) {
      reveal(true);
      await vi.waitFor(() => expect(settingsMenu.classList.contains("hidden")).toBe(false));
    }
    reveal(false);
    await vi.waitFor(() => expect(settingsMenu.classList.contains("hidden")).toBe(true));
  });

  it("asks for the Dictionary's target program each time the menu opens", async () => {
    // F1 (2026-11-23): Rust no longer sends every app switch to the menu. The
    // menu asks on open and shows "Detecting…" meanwhile, so a reopened menu
    // never shows the previous program's name.
    const answers: ((name: string) => void)[] = [];
    invoke.mockImplementation((command: string, args?: Record<string, unknown>) =>
      command === "get_foreground_app"
        ? new Promise((resolve) => answers.push(resolve))
        : answerLikeTheApp(command, args),
    );
    const targetProgram = () => document.getElementById("menu-target-app-name")!.textContent;

    expect(startupCommands).not.toContain("get_foreground_app");
    expect(listeners.has("foreground-app-changed")).toBe(false);
    for (const program of ["notepad", "Code"]) {
      await page().openMenu();
      expect(targetProgram()).toBe("Detecting…");
      answers.at(-1)!(program);
      await vi.waitFor(() => expect(targetProgram()).toBe(program));
      await page().collapseOverlay();
    }
    expect(commandCalls("get_foreground_app")).toHaveLength(2);
  });

  it("starts a recording with the model the app is saving, not the one the page still shows", async () => {
    // Bug (F3, 2026-11-21): Live, Standard, Live quickly left the page on Live
    // while the app had saved Standard, so a recording streamed Live audio to a
    // Standard session. The page keeps its older settings while the model
    // saves, so a recording asks the app; Rust reads the model it saved.
    let finishSave!: () => void;
    invoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
      if (command !== "app_save_settings") return answerLikeTheApp(command, args);
      const saved = answerLikeTheApp(command, args);
      return new Promise((resolve) => (finishSave = () => resolve(saved)));
    });
    const modelSelect = document.getElementById("menu-model-select") as HTMLSelectElement;
    expect(modelSelect.value).toBe(DEFAULT_TRANSCRIPTION_MODEL);

    modelSelect.value = LIVE_TRANSCRIPTION_MODEL;
    modelSelect.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(finishSave).toBeDefined());
    listeners.get("toggle-recording")!({ payload: undefined });
    await vi.waitFor(() => expect(commandCalls("worker_start_session")).toHaveLength(1));

    expect(commandCalls("app_get_settings")).toHaveLength(1);
    expect(commandCalls("worker_start_session")[0][1]).toEqual({ recordingId: "rec-live" });

    // Puts Standard back for the tests after this one.
    finishSave();
    await returnToIdle();
    invoke.mockImplementation(answerLikeTheApp);
    modelSelect.value = DEFAULT_TRANSCRIPTION_MODEL;
    modelSelect.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(savedSettings.transcriptionModel).toBe(DEFAULT_TRANSCRIPTION_MODEL));
  });

  for (const input of ["click", "Enter"]) {
    it(`cancels a saved recording's retry on ${input} on the pill while it reads its settings`, async () => {
      // While the model saves, a retry asks the app for its settings.
      let finishSave!: () => void;
      let answerSettings!: () => void;
      await openMenuWith(recordings);
      invoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
        const answer = answerLikeTheApp(command, args);
        if (command === "app_save_settings") return new Promise((resolve) => (finishSave = () => resolve(answer)));
        if (command === "app_get_settings") return new Promise((resolve) => (answerSettings = () => resolve(answer)));
        return answer;
      });
      document.getElementById("menu-model-select")!.dispatchEvent(new Event("change"));
      await vi.waitFor(() => expect(finishSave).toBeDefined());
      cards().querySelector<HTMLButtonElement>(".recording-transcribe")!.click();
      await settled();
      expect([widget().dataset.state, commandCalls("app_get_settings").length]).toEqual(["transcribing", 1]);

      if (input === "click") widget().click();
      else widget().dispatchEvent(new KeyboardEvent("keydown", { key: input, bubbles: true, cancelable: true }));
      await settled();
      expect(widget().dataset.state).toBe("idle");

      answerSettings();
      finishSave();
      await settled();
      expect([widget().dataset.state, commandCalls("worker_start_session")]).toEqual(["idle", []]);
    });
  }

  it("shows a failure as a notice on the pill without opening the menu", async () => {
    // Bug (fixed in 38cabe0): every failure forced the menu open over the user's work.
    await startDictation("recording");

    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "error", text: "Network down" } },
    });
    await vi.waitFor(() => expect(widget().dataset.notice).toBe("true"));

    expect([
      widget().dataset.state,
      document.getElementById("widget-notice-text")!.textContent,
      widget().title,
      menuShown(),
    ]).toEqual(["idle", "Network down", "Network down", false]);
  });

  it("disables Open raw audio when an import fails before it saves a recording", async () => {
    // Bug: the failure panel kept the button pointing at the last failed
    // dictation, so it opened that earlier audio after an unrelated import error.
    const openRecording = document.getElementById("failure-open-recording") as HTMLButtonElement;
    await startDictation("recording");
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "error", text: "Network down" } },
    });
    await vi.waitFor(() => expect(widget().dataset.state).toBe("idle"));
    expect(openRecording.disabled).toBe(false);

    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "recording_import") throw new Error("Could not copy the audio file");
      return answerLikeTheApp(command, args);
    });
    document.getElementById("menu-import-audio")!.click();
    await settled();
    openRecording.click();

    expect([
      document.getElementById("failure-message")!.textContent,
      openRecording.disabled,
      commandCalls("recording_open"),
    ]).toEqual(["Could not copy the audio file", true, []]);
  });

  it("opens the shown failure's recording while a newer failure is still saving", async () => {
    // Bug: the button read the controller's latest failed recording, so a second
    // failure redirected the first panel's button before its own panel showed.
    const recordingIds = ["rec-1", "rec-2"];
    let finishSave!: () => void;
    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "recording_begin") return recordingIds.shift();
      if (command === "recording_finish" && args?.recordingId === "rec-2") {
        return new Promise((resolve) => (finishSave = () => resolve(undefined)));
      }
      return answerLikeTheApp(command, args);
    });
    const failWithSessionError = async (text: string) => {
      await startDictation("recording");
      listeners.get("worker-session-event")!({ payload: { session_id: "session-live", event: { type: "error", text } } });
      await settled();
    };
    const openedAfterClick = () => {
      invoke.mockClear();
      document.getElementById("failure-open-recording")!.click();
      return [document.getElementById("failure-message")!.textContent!.split(".")[0], commandCalls("recording_open")];
    };

    await failWithSessionError("First failure");
    await failWithSessionError("Second failure");
    expect(openedAfterClick()).toEqual(["First failure", [["recording_open", { recordingId: "rec-1" }]]]);
    finishSave();
    await settled();
    expect(openedAfterClick()).toEqual(["Second failure", [["recording_open", { recordingId: "rec-2" }]]]);
  });
});

describe("Windows update", () => {
  // What the update did, in order, with the pill's state when it installed.
  let steps: string[] = [];
  let installFails = false;
  // Settles when the fake installer finishes; a test may hold it.
  let installing: Promise<void> = Promise.resolve();
  const update = {
    version: "9.9.9",
    download: vi.fn(async () => void steps.push("download")),
    install: vi.fn(async () => {
      steps.push(`install while ${widget().dataset.state}`);
      await installing;
      if (installFails) throw new Error("installer failed");
    }),
    downloadAndInstall: vi.fn(async () => {
      await update.download();
      await update.install();
    }),
  };
  const toastText = () => document.getElementById("toast")!.textContent;

  beforeEach(async () => {
    holdTranscription = false;
    dictating = true;
    await returnToIdle();
    steps = [];
    installFails = false;
    installing = Promise.resolve();
    vi.mocked(check).mockResolvedValue(update as never);
    vi.mocked(relaunch).mockImplementation(async () => void steps.push("relaunch"));
  });

  it("installs an accepted update at once and relaunches when no dictation runs", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);

    await page().checkForUpdates();

    expect(steps).toEqual(["download", "install while idle", "relaunch"]);
  });

  it("downloads, installs and relaunches nothing when the user declines", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(false);

    await page().checkForUpdates();

    expect(steps).toEqual([]);
  });

  it("keeps the current app and says so when an accepted update fails", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    installFails = true;

    await page().checkForUpdates();

    expect([steps, toastText()]).toEqual([
      ["download", "install while idle"],
      "Update failed. Your current app and settings are unchanged.",
    ]);
    // Dictations start again once the install has failed.
    await startDictation("recording");
  });

  it("installs only once a running dictation has pasted its text, then starts no new one", async () => {
    // F1 (2026-11-28): the installer closes the app, so installing during a
    // dictation lost the recording's end and its transcript.
    vi.spyOn(window, "confirm").mockReturnValue(true);
    await startDictation("recording");

    const checking = page().checkForUpdates();
    await settled();
    expect([steps, toastText()]).toEqual([["download"], "The update will install when this dictation finishes."]);

    widget().click();
    await settled();
    holdPaste = true;
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "final", text: "Hello" } },
    });
    await settled();
    expect([steps, widget().dataset.state]).toEqual([["download"], "transcribing"]);

    let finishInstall!: () => void;
    installing = new Promise((resolve) => (finishInstall = resolve));
    finishPaste!();
    holdPaste = false;
    await settled();
    expect(steps).toEqual(["download", "install while idle"]);

    // The pill, its microphone button and both shortcuts all start nothing now.
    invoke.mockClear();
    widget().click();
    document.getElementById("btn-mic")!.click();
    listeners.get("toggle-recording")!({ payload: undefined });
    listeners.get("press-to-talk-start")!({ payload: undefined });
    listeners.get("press-to-talk-stop")!({ payload: undefined });
    await settled();
    expect([widget().dataset.state, toastText(), commandCalls("recording_begin")]).toEqual([
      "idle",
      "Installing the OpenWhisper update…",
      [],
    ]);

    finishInstall();
    await checking;
    expect(steps).toEqual(["download", "install while idle", "relaunch"]);
  });
});

describe("settings the page shows", () => {
  const PILL = { width: 92, height: 28, visible: true };
  const PILL_WITH_BUBBLE = { width: 188, height: 72, visible: true };
  const completeSettings = {
    hasOpenaiApiKey: true,
    openaiApiKeyPreview: "sk-...abcd" as string | null,
    transcriptionModel: LIVE_TRANSCRIPTION_MODEL,
    transcriptionPrompt: "Names: Zoon.",
    refineEnabled: false,
    refinePrompt: "Use British spelling.",
    showIdlePill: false,
    holdToTalk: false,
  };
  const withoutKey = { ...completeSettings, hasOpenaiApiKey: false, openaiApiKeyPreview: null };
  const field = (id: string) => document.getElementById(id) as HTMLInputElement;
  const bubbleShown = () => !document.getElementById("api-key-bubble")!.classList.contains("hidden");
  // The window size and visibility the page asked for. Every layout also
  // carries the page's devicePixelRatio, which Windows' text size changes.
  const layouts = () =>
    commandCalls("overlay_apply_layout").map(([, layout]) => {
      expect(layout?.devicePixelRatio).toBe(window.devicePixelRatio);
      const { devicePixelRatio: _ratio, ...size } = layout ?? {};
      return size;
    });
  const answerWith = (overrides: Record<string, () => unknown>) =>
    invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command in overrides ? overrides[command]() : answerLikeTheApp(command, args),
    );
  const refuse = (reason: string) => () => Promise.reject(reason);

  function switchIdlePill(shown: boolean) {
    field("menu-show-idle-pill-toggle").checked = shown;
    field("menu-show-idle-pill-toggle").dispatchEvent(new Event("change"));
    return settled();
  }

  function typeKey(key: string) {
    field("menu-key-input").dispatchEvent(new Event("beforeinput"));
    field("menu-key-input").value = key;
    field("menu-key-input").dispatchEvent(new Event("input"));
  }

  function leaveKeyBox() {
    field("menu-key-input").dispatchEvent(new Event("blur"));
    return settled();
  }

  function saveKey(key: string) {
    typeKey(key);
    return leaveKeyBox();
  }

  function switchHoldToTalk() {
    field("menu-hold-to-talk-toggle").dispatchEvent(new Event("change"));
    return settled();
  }

  const savedKeys = () =>
    commandCalls("app_save_settings").flatMap(([, { change }]) => ("openaiApiKey" in change ? [change.openaiApiKey] : []));

  beforeEach(() => {
    holdTranscription = false;
    holdPaste = false;
    dictating = true;
    savedSettings = { ...completeSettings, showIdlePill: true };
  });

  it("shows every loaded setting and sends one layout", async () => {
    savedSettings = completeSettings;
    await loadPage();

    expect([
      bubbleShown(),
      document.getElementById("menu-key-status")!.textContent,
      field("menu-key-input").value,
      field("menu-model-select").value,
      field("menu-prompt-input").value,
      field("menu-refine-toggle").checked,
      field("menu-refine-prompt-input").value,
      field("menu-show-idle-pill-toggle").checked,
      field("menu-hold-to-talk-toggle").checked,
    ]).toEqual([
      false,
      "Key configured",
      "sk-...abcd",
      LIVE_TRANSCRIPTION_MODEL,
      "Names: Zoon.",
      false,
      "Use British spelling.",
      false,
      false,
    ]);
    expect(layouts()).toEqual([{ ...PILL, visible: false }]);
  });

  it("hides the key bubble until the settings have loaded", async () => {
    let answer!: (settings: typeof savedSettings) => void;
    answerWith({ app_get_settings: () => new Promise((resolve) => (answer = resolve)) });
    await loadPage();
    expect([bubbleShown(), layouts()]).toEqual([false, []]);

    answer({ ...withoutKey, showIdlePill: true });
    await settled();
    expect([bubbleShown(), field("menu-key-input").value, layouts()]).toEqual([true, "", [PILL_WITH_BUBBLE]]);
  });

  it("starts a recording with the loaded settings without asking the app again", async () => {
    await loadPage();

    await startDictation("recording");
    expect([bubbleShown(), commandCalls("app_get_settings").length]).toEqual([false, 1]);
    await returnToIdle();
  });

  it("shows the key bubble and the idle pill after a failed load, and a recording asks the app again", async () => {
    answerWith({ app_get_settings: refuse("Settings file is locked") });
    await loadPage();
    expect([bubbleShown(), layouts()]).toEqual([true, [PILL_WITH_BUBBLE]]);

    invoke.mockImplementation(answerLikeTheApp);
    await startDictation("recording");
    expect([bubbleShown(), commandCalls("app_get_settings").length, layouts()]).toEqual([
      false,
      2,
      [PILL_WITH_BUBBLE, PILL],
    ]);
    await returnToIdle();
    expect([bubbleShown(), layouts().at(-1)]).toEqual([true, PILL_WITH_BUBBLE]);
  });

  it("shows the key bubble and the idle pill when reloading after a failed save fails too", async () => {
    savedSettings = completeSettings;
    await loadPage();
    answerWith({ app_save_settings: refuse("Disk is full"), app_get_settings: refuse("Disk is full") });
    await switchIdlePill(true);

    expect([bubbleShown(), layouts()]).toEqual([true, [{ ...PILL, visible: false }, PILL_WITH_BUBBLE]]);
    invoke.mockImplementation(answerLikeTheApp);
    await startDictation("recording");
    expect(commandCalls("app_get_settings")).toHaveLength(3);
    await returnToIdle();
  });

  it("sends one layout each time a key is added or cleared", async () => {
    savedSettings = { ...withoutKey, showIdlePill: true };
    await loadPage();

    savedSettings = { ...completeSettings, showIdlePill: true };
    await saveKey("sk-abcd");
    expect([bubbleShown(), layouts()]).toEqual([false, [PILL_WITH_BUBBLE, PILL]]);

    savedSettings = { ...withoutKey, showIdlePill: true };
    await saveKey("");
    expect([bubbleShown(), layouts()]).toEqual([true, [PILL_WITH_BUBBLE, PILL, PILL_WITH_BUBBLE]]);
  });

  it("shows the stored key's preview in an untouched key box after another setting saves or fails to", async () => {
    await loadPage();

    await switchHoldToTalk();
    expect(field("menu-key-input").value).toBe("sk-...abcd");
    answerWith({ app_save_settings: refuse("Disk is full") });
    await switchHoldToTalk();
    await leaveKeyBox();
    expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", []]);
  });

  it("keeps a typed key whose save fails, saves it on leaving the box again, then shows its preview", async () => {
    await loadPage();
    answerWith({ app_save_settings: refuse("Credential store is locked") });
    await saveKey("sk-typed");
    expect(field("menu-key-input").value).toBe("sk-typed");

    answerWith({});
    await leaveKeyBox();
    await leaveKeyBox();
    expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", ["sk-typed", "sk-typed"]]);
  });

  for (const [outcome, load] of [
    ["finds a stored key", () => savedSettings],
    ["finds no key", () => withoutKey],
    ["fails", refuse("Settings file is locked")],
  ] as const) {
    it(`keeps a key typed while the settings load and saves it on leaving the box when the load ${outcome}`, async () => {
      let finishLoad!: () => void;
      answerWith({ app_get_settings: () => new Promise<void>((resolve) => (finishLoad = resolve)).then(load) });
      await loadPage();
      typeKey("sk-typed");
      finishLoad();
      await settled();
      expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-typed", []]);

      await leaveKeyBox();
      expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", ["sk-typed"]]);
    });
  }

  it("keeps a typed key when another setting saves or fails to, and saves it on leaving the box", async () => {
    await loadPage();
    typeKey("sk-typed");

    await switchHoldToTalk();
    expect(field("menu-key-input").value).toBe("sk-typed");
    answerWith({ app_save_settings: refuse("Disk is full") });
    await switchHoldToTalk();
    expect(field("menu-key-input").value).toBe("sk-typed");

    answerWith({});
    await leaveKeyBox();
    expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", ["sk-typed"]]);
  });

  it("replaces the stored key's preview with a key typed while the stored key is still being read", async () => {
    await loadPage();
    let finishRead!: (key: string) => void;
    answerWith({ app_get_openai_api_key: () => new Promise((resolve) => (finishRead = resolve)) });
    field("menu-key-input").focus();
    // The caret left the selected preview (End), then a key was typed.
    field("menu-key-input").dispatchEvent(new Event("beforeinput"));
    field("menu-key-input").value += "x";
    field("menu-key-input").dispatchEvent(new Event("input"));
    finishRead("sk-stored");
    await settled();
    expect(field("menu-key-input").value).toBe("x");

    answerWith({});
    await leaveKeyBox();
    expect(savedKeys()).toEqual(["x"]);
  });

  it("keeps the stored key when Backspace at the start of its preview deletes nothing", async () => {
    await loadPage();
    answerWith({ app_get_openai_api_key: () => new Promise(() => {}) });
    field("menu-key-input").focus();
    field("menu-key-input").setSelectionRange(0, 0);
    field("menu-key-input").dispatchEvent(new InputEvent("beforeinput", { inputType: "deleteContentBackward" }));
    await leaveKeyBox();
    expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", []]);
  });

  it("keeps a newer key typed while an earlier one saves", async () => {
    await loadPage();
    let finishSave!: (settings: typeof savedSettings) => void;
    answerWith({ app_save_settings: () => new Promise((resolve) => (finishSave = resolve)) });
    await saveKey("sk-first");
    typeKey("sk-second");
    finishSave(savedSettings);
    await settled();
    expect(field("menu-key-input").value).toBe("sk-second");

    answerWith({});
    await leaveKeyBox();
    expect([field("menu-key-input").value, savedKeys()]).toEqual(["sk-...abcd", ["sk-first", "sk-second"]]);
  });

  for (const [box, setting] of [
    ["menu-prompt-input", "transcriptionPrompt"],
    ["menu-refine-prompt-input", "refinePrompt"],
  ] as const) {
    it(`keeps a newer ${setting} typed while an earlier one saves`, async () => {
      await loadPage();
      let finishSave!: () => void;
      answerWith({ app_save_settings: () => new Promise<void>((resolve) => (finishSave = resolve)).then(() => savedSettings) });
      const type = (text: string) => {
        field(box).value = text;
        field(box).dispatchEvent(new Event("input"));
      };
      type("Alpha");
      field(box).dispatchEvent(new Event("blur"));
      type("Beta");
      finishSave();
      await settled();
      expect(field(box).value).toBe("Beta");

      answerWith({});
      field(box).dispatchEvent(new Event("blur"));
      await settled();
      const saved = commandCalls("app_save_settings").map(([, { change }]) => change[setting]);
      expect([field(box).value, saved]).toEqual(["Beta", ["Alpha", "Beta"]]);
    });
  }

  it("sends one layout each time the idle pill is hidden or shown, and none for other settings", async () => {
    await loadPage();

    await switchIdlePill(false);
    expect(layouts()).toEqual([PILL, { ...PILL, visible: false }]);
    await switchIdlePill(true);
    expect(layouts()).toEqual([PILL, { ...PILL, visible: false }, PILL]);

    await switchHoldToTalk();
    expect([commandCalls("app_save_settings").length, layouts().length]).toEqual([3, 3]);
  });

  it("fits a toast in the closed-menu window, shown with the idle pill hidden, until it hides", async () => {
    // Bug: the 28 px window clipped every toast shown with the menu closed.
    savedSettings = completeSettings;
    await loadPage();
    const toast = document.getElementById("toast")!;
    vi.spyOn(toast, "getBoundingClientRect").mockReturnValue({ width: 240, height: 34 } as DOMRect);
    await startDictation("transcribing");
    vi.useFakeTimers();
    widget().click();
    await vi.waitFor(() => expect(toast.classList.contains("hidden")).toBe(false));
    expect(layouts().at(-1)).toEqual({ width: 240, height: 52 + 34, visible: true });

    await vi.advanceTimersByTimeAsync(4000);
    vi.useRealTimers();
    expect(layouts().at(-1)).toEqual({ ...PILL, visible: false });
  });

  it("retries a window layout Windows refused when a setting is next saved", async () => {
    await loadPage();
    await page().openMenu();
    await settled();
    answerWith({ overlay_apply_layout: refuse("Overlay placement did not settle") });
    await expect(page().collapseOverlay()).rejects.toBe("Overlay placement did not settle");
    answerWith({});
    invoke.mockClear();

    await switchHoldToTalk();
    expect(layouts()).toEqual([PILL]);
  });

  it("says why a recording, folder or page did not open", async () => {
    await loadPage();
    await startDictation("recording");
    listeners.get("worker-session-event")!({
      payload: { session_id: "session-live", event: { type: "error", text: "Network down" } },
    });
    await openMenuWith(recordings);
    const openings = [
      [() => cards().querySelector<HTMLElement>(".recording-row")!, "recording_open", "Could not open recording"],
      [() => field("failure-open-recording"), "recording_open", "Could not open recording"],
      [() => field("menu-open-recordings"), "recordings_open_folder", "Could not open recordings folder"],
      [() => field("menu-open-logs"), "logs_open_folder", "Could not open log folder"],
      [() => field("menu-key-link"), "open_api_keys_page", "Could not open the API keys page"],
    ] as const;

    for (const [button, command, failureText] of openings) {
      for (const [reason, shown] of [["Access denied", "Access denied"], ["", failureText]]) {
        invoke.mockClear();
        answerWith({ [command]: refuse(reason) });
        button().click();
        await settled();
        expect([commandCalls(command).length, document.getElementById("toast")!.textContent]).toEqual([1, shown]);
      }
    }
  });
});

describe("microphone choices", () => {
  const microphone = (deviceId: string, label: string) =>
    ({ kind: "audioinput", deviceId, label }) as MediaDeviceInfo;
  const choices = () => [...document.getElementById("mic-list")!.children] as HTMLElement[];
  const shown = () =>
    choices().map((choice) => [
      choice.textContent,
      choice.getAttribute("aria-pressed"),
      choice.classList.contains("selected"),
    ]);

  for (const [name, key] of [["Enter", "Enter"], ["Space", " "]]) {
    it(`records from the microphone chosen with ${name}`, async () => {
      vi.mocked(navigator.mediaDevices.enumerateDevices).mockResolvedValueOnce([
        microphone("usb-mic", "USB microphone"),
      ]);
      await loadPage();
      await page().openMenu();
      // Tab stops at each choice.
      expect(choices().map((choice) => choice.tabIndex)).toEqual([0, 0]);
      expect(shown()).toEqual([
        ["System default", "true", true],
        ["USB microphone", "false", false],
      ]);

      choices()[1].focus();
      expect(document.activeElement).toBe(choices()[1]);
      pressKey(choices()[1], key);
      await settled();

      expect([menuShown(), shown()]).toEqual([
        false,
        [
          ["System default", "false", false],
          ["USB microphone", "true", true],
        ],
      ]);
      await startDictation("recording");
      expect(navigator.mediaDevices.getUserMedia).toHaveBeenLastCalledWith({
        audio: { deviceId: { exact: "usb-mic" } },
      });
      await returnToIdle();
    });
  }

  describe("listing", () => {
    const names = () => choices().map((choice) => choice.textContent);

    beforeEach(() => {
      vi.mocked(navigator.mediaDevices.getUserMedia).mockReset();
    });

    afterEach(() => {
      vi.mocked(navigator.mediaDevices.getUserMedia).mockReset();
      vi.mocked(navigator.mediaDevices.enumerateDevices).mockReset();
    });

    it("opens no microphone at startup or on a device change while the names are visible", async () => {
      const { enumerateDevices, getUserMedia } = navigator.mediaDevices;
      vi.mocked(enumerateDevices).mockResolvedValue([microphone("usb-mic", "USB microphone")]);
      await loadPage();
      expect(names()).toEqual(["System default", "USB microphone"]);

      vi.mocked(enumerateDevices).mockResolvedValue([
        microphone("usb-mic", "USB microphone"),
        microphone("headset", "Headset"),
      ]);
      navigator.mediaDevices.dispatchEvent(new Event("devicechange"));
      await settled();

      expect(names()).toEqual(["System default", "USB microphone", "Headset"]);
      expect(getUserMedia).not.toHaveBeenCalled();
    });

    it("opens and closes one microphone when a name is hidden, then shows the real names", async () => {
      const { enumerateDevices, getUserMedia } = navigator.mediaDevices;
      const stop = vi.fn();
      vi.mocked(enumerateDevices)
        .mockResolvedValueOnce([microphone("", "")])
        .mockResolvedValueOnce([microphone("usb-mic", "USB microphone"), microphone("headset", "Headset")]);
      vi.mocked(getUserMedia).mockResolvedValue({ getTracks: () => [{ stop }] } as unknown as MediaStream);
      await loadPage();

      expect(names()).toEqual(["System default", "USB microphone", "Headset"]);
      expect(vi.mocked(getUserMedia).mock.calls).toEqual([[{ audio: true }]]);
      expect(stop).toHaveBeenCalledTimes(1);
    });

    it("numbers the microphones when permission is refused", async () => {
      const { enumerateDevices, getUserMedia } = navigator.mediaDevices;
      vi.mocked(enumerateDevices).mockResolvedValue([microphone("", "")]);
      vi.mocked(getUserMedia).mockRejectedValue(new DOMException("refused", "NotAllowedError"));
      await loadPage();

      expect(names()).toEqual(["System default", "Microphone 1"]);
      expect(getUserMedia).toHaveBeenCalledTimes(1);
    });
  });
});
