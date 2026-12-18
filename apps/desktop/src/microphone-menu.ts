// The Microphone part of the menu and the pill's level meter: lists the
// microphones, keeps the chosen one, builds the capture the dictation records
// with (microphone-capture.ts, or the Mac's native-microphone-capture.ts) and
// draws its meter (meter.ts). main.ts draws the menu first; this looks up its
// elements by id.

import { Channel } from "@tauri-apps/api/core";
import { METER_SLICES, startMeter } from "./meter";
import { createMicrophoneCapture } from "./microphone-capture";
import { createNativeMicrophoneCapture, isMacApp, withBrowserFallback } from "./native-microphone-capture";
import type { Invoke } from "./recording-pipeline";

type MicDevice = { id: string; label: string };

/** What the microphone menu needs from the page. */
export type MicrophoneMenuDeps = {
  invoke: Invoke;
  isRecording: () => boolean;
  showToast: (message: string, durationMs?: number) => void;
  /** Stops the recording and transcribes what it holds, after the audio device failed. */
  endRecordingEarly: () => void;
  closeMenu: () => void;
  log: (message: string) => void;
};

// The scrolling waveform while recording; new bars enter on the right.
const METER_BAR_WIDTH = 3;
const METER_COLOR = "#9ef0c9";

export function createMicrophoneMenu(deps: MicrophoneMenuDeps) {
  const { invoke, log } = deps;
  const micList = document.getElementById("mic-list")!;
  const meterCanvas = document.getElementById("meter-canvas") as HTMLCanvasElement;
  const widget = document.getElementById("widget")!;

  // Stops the recording meter; null when none is running.
  let meterStop: (() => void) | null = null;
  let micDevices: MicDevice[] = [];
  let selectedMicId = "default";

  // The picked microphone was gone, so the system default is now the choice.
  function fellBackToDefaultMicrophone() {
    selectedMicId = "default";
    renderMicList();
  }

  function endedEarly() {
    deps.showToast("Recording stopped early: the audio device failed. Transcribing what was recorded.", 8000);
    deps.endRecordingEarly();
  }

  const browserMicrophone = createMicrophoneCapture({
    selectedMicrophoneId: () => selectedMicId,
    onFellBackToDefaultMicrophone: fellBackToDefaultMicrophone,
    onSourceChanged() {
      if (meterStop) startLevelMeter();
    },
    onAudioLost(keptShare) {
      deps.showToast(
        `Only ${Math.round(keptShare * 100)}% of your sound is being recorded. Switch your speaker or headphones, then record again.`,
        8000,
      );
    },
    onEndedEarly: endedEarly,
    log,
  });
  // The Mac records with its native microphone (native-microphone-capture.ts),
  // which gives its first sound about 0.5 s sooner than WebKit's.
  const macApp = isMacApp();
  const capture = macApp
    ? withBrowserFallback(
        createNativeMicrophoneCapture({
          invoke,
          openChannel: (onMessage) => new Channel<ArrayBuffer>(onMessage),
          selectedMicrophoneId: () => selectedMicId,
          onFellBackToDefaultMicrophone: fellBackToDefaultMicrophone,
          onEndedEarly: endedEarly,
          log,
        }),
        browserMicrophone,
        log,
      )
    : browserMicrophone;

  function startLevelMeter() {
    widget.dataset.silent = "true";
    meterStop?.();
    const input = capture.meterInput();
    meterStop = input && startMeter(input, {
      draw: drawMeter,
      isRecording: deps.isRecording,
      setSilent: (silent) => {
        widget.dataset.silent = String(silent);
      },
    });
  }

  function stopLevelMeter() {
    if (meterStop) {
      meterStop();
      meterStop = null;
      delete widget.dataset.silent;
    }
  }

  function drawMeter(history: readonly number[]) {
    const canvas = meterCanvas;
    const context = canvas.getContext("2d");
    if (!context) return;
    const { width, height } = canvas;
    context.fillStyle = METER_COLOR;
    context.clearRect(0, 0, width, height);
    context.beginPath();
    const sliceWidth = width / METER_SLICES;
    const firstSlice = METER_SLICES - history.length;
    history.forEach((value, index) => {
      let fraction = value / 255;
      if (fraction < 0.05) fraction += 0.05;
      const top = (height / 2) * fraction;
      context.rect((firstSlice + index) * sliceWidth, top, METER_BAR_WIDTH, height - 2 * top);
    });
    context.fill();
  }

  async function listMicrophones() {
    const devices = await navigator.mediaDevices.enumerateDevices();
    return devices.filter((d) => d.kind === "audioinput");
  }

  async function refreshMicDevices() {
    // The Mac's native microphone opens microphones by name.
    if (macApp) {
      const names = (await invoke("native_microphone_list").catch(() => [])) as string[];
      micDevices = names.map((name) => ({ id: name, label: name }));
      renderMicList();
      return;
    }
    let microphones = await listMicrophones();
    // Names stay hidden until the microphone is allowed; opening one asks for that.
    if (microphones.some((d) => !d.label)) {
      try {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        stream.getTracks().forEach((t) => t.stop());
      } catch {
        // permission denied — unnamed microphones are numbered
      }
      microphones = await listMicrophones();
    }
    micDevices = microphones.map((d, i) => ({ id: d.deviceId, label: d.label || `Microphone ${i + 1}` }));
    renderMicList();
  }

  function renderMicList() {
    micList.innerHTML = "";
    const all: MicDevice[] = [{ id: "default", label: "System default" }, ...micDevices];
    for (const dev of all) {
      const selected = dev.id === selectedMicId;
      const el = document.createElement("button");
      el.type = "button";
      el.className = `menu-item${selected ? " selected" : ""}`;
      el.setAttribute("aria-pressed", String(selected));
      el.textContent = dev.label;
      el.addEventListener("click", () => {
        selectedMicId = dev.id;
        renderMicList();
        deps.closeMenu();
      });
      micList.appendChild(el);
    }
  }

  void refreshMicDevices();
  // Ready before the first shortcut press; a failure is retried then. The Mac
  // builds it only if its native microphone fails.
  if (!macApp) browserMicrophone.warmUp();
  if (navigator.mediaDevices?.addEventListener) {
    navigator.mediaDevices.addEventListener("devicechange", () => void refreshMicDevices());
  }

  return { capture, startMeter: startLevelMeter, stopMeter: stopLevelMeter };
}
