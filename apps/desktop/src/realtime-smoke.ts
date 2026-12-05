// The development builds' Live smoke run (qa/windows-overlay/realtime-target-smoke.py):
// one normal dictation, started and stopped as the shortcut does, whose
// microphone plays fixed 16-bit PCM instead. Everything after the microphone
// (the backup, the Live session, typing into the target field and the final
// paste) is the real dictation flow.
import type { AudioCapture, DictationController, DictationSettings } from "./dictation-controller";
import { isLiveTranscription } from "./models";

/** Plays PCM chunks to the dictation, one every intervalMs, as a microphone would. */
function testAudioCapture(chunks: ArrayBuffer[], intervalMs: number) {
  let active = false;
  let nextChunk: ReturnType<typeof setTimeout> | undefined;
  let markPlayed = () => undefined as void;
  // Settles once every chunk is sent, or capture stops first.
  const played = new Promise<void>((resolve) => {
    markPlayed = resolve;
  });
  function end() {
    active = false;
    clearTimeout(nextChunk);
    markPlayed();
  }
  const capture: AudioCapture = {
    async start(onAudio) {
      active = true;
      const playFrom = (index: number) => {
        if (!active) return;
        if (index === chunks.length) return markPlayed();
        onAudio(chunks[index]);
        nextChunk = setTimeout(() => playFrom(index + 1), intervalMs);
      };
      playFrom(0);
    },
    isActive: () => active,
    stop: async () => end(),
    discard: end,
  };
  return { capture, played };
}

/**
 * The dictation's capture, `microphone` except while a smoke run plays its
 * test audio, and the run itself.
 */
export function createRealtimeSmokeRun(
  microphone: AudioCapture,
  settings: () => Promise<DictationSettings>,
) {
  let testAudio: AudioCapture | null = null;
  const current = () => testAudio ?? microphone;
  const capture: AudioCapture = {
    start: (onAudio) => current().start(onAudio),
    isActive: () => current().isActive(),
    stop: () => current().stop(),
    discard: () => current().discard(),
  };

  // Resolves once the dictation is stopped and finalized; its result, or its
  // failure, shows on the pill and in the target field as for any dictation.
  async function run(dictation: DictationController, chunksBase64: string[], intervalMs = 100) {
    // Read into a name, so the later state check is not narrowed by this one.
    const stateAtStart = dictation.state;
    if (stateAtStart !== "idle") throw new Error(`Cannot start smoke test while state=${stateAtStart}`);
    if (!isLiveTranscription((await settings()).transcriptionModel)) {
      throw new Error("Choose Live transcription before the realtime smoke test");
    }
    // The test audio arrives as base64 text.
    const chunks = chunksBase64.map(
      (chunk) => Uint8Array.from(atob(chunk), (char) => char.charCodeAt(0)).buffer,
    );
    const audio = testAudioCapture(chunks, intervalMs);
    testAudio = audio.capture;
    try {
      await dictation.toggleRecording();
      // A start that failed or was cancelled already ended the dictation.
      if (dictation.state !== "recording") return;
      await audio.played;
      await dictation.stopRecording();
    } finally {
      testAudio = null;
    }
  }

  return { capture, run };
}
