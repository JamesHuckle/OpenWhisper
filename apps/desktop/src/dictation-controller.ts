import audioRules from "../../../packages/protocol/audio-rules.json";
import { errorMessage } from "./error-message";
import { isLiveTranscription, type TranscriptionModel } from "./models";
import { AudioUploadQueue, sendAudioChunk, type Invoke } from "./recording-pipeline";
import { deliverFinalTranscript, type TargetWrite } from "./target-write";

export type TranscriptEvent = { type: "partial" | "final" | "warning" | "error"; text: string };
// One update the app pushes for a session; a final or error event is its last.
export type WorkerSessionEvent = { session_id: string; event: TranscriptEvent };
// "starting" shows the listening pill the moment the shortcut is pressed,
// while the microphone is still opening.
export type WidgetState = "idle" | "starting" | "recording" | "transcribing";

/** The settings a dictation reads when it starts. */
export type DictationSettings = {
  hasOpenaiApiKey: boolean;
  transcriptionModel: TranscriptionModel;
};

/** The microphone, captured as 16-bit PCM (pcm-capture.ts). */
export type AudioCapture = {
  /**
   * Opens the microphone and sends its audio to onAudio as it is captured. A
   * start discarded while it opens captures nothing and closes its microphone.
   */
  start: (onAudio: (chunk: ArrayBuffer) => void) => Promise<void>;
  /** True while capture runs. */
  isActive: () => boolean;
  /** Stops capture after sending its last samples to onAudio. */
  stop: () => Promise<void>;
  /** Stops capture at once, dropping unsent samples, and closes the microphone. */
  discard: () => void;
};

/** What the dictation flow needs from the app and the page. */
export type DictationDeps = {
  invoke: Invoke;
  capture: AudioCapture;
  /** The settings the menu shows, asked of the app only when unknown. */
  settings: () => Promise<DictationSettings>;
  /** True when the settings are loaded and have no OpenAI key. */
  apiKeyKnownMissing: () => boolean;
  /** Shows the new state on the pill. */
  setState: (next: WidgetState) => void;
  showToast: (message: string, durationMs?: number) => void;
  /** Shows a failed dictation: the pill notice and the menu's failure panel. */
  showFailure: (message: string, recordingSaved: boolean) => void;
  clearNotice: () => void;
  /** Capture runs: start the waveform and the silence check. */
  startMeter: () => void;
  /** Stops them. */
  stopMeter: () => void;
  /** Shows the transcript so far on the pill; final is true for a finished piece. */
  showTranscript: (text: string, final: boolean) => void;
  clearTranscript: () => void;
  /** A saved recording was added or changed. */
  recordingsChanged: () => void;
  closeMenu: () => void;
  log: (message: string) => void;
};

export type DictationController = ReturnType<typeof createDictationController>;

// How long a cancel waits for the microphone to stop; its last samples arrive
// within 250 ms (microphone-capture.ts) or not at all.
const CANCEL_STOP_LIMIT_MS = 500;

/**
 * The dictation flow: starting and stopping a recording, its saved backup,
 * its transcription session, cancel at any point, and delivering the result.
 * It holds every piece of its state; the page only shows it.
 */
export function createDictationController(deps: DictationDeps) {
  const { invoke, capture, log } = deps;

  // One microphone capture's audio on its way to its recording.
  function newCaptureAudio() {
    let markCancelled = () => undefined as void;
    const cancelled = new Promise<void>((resolve) => {
      markCancelled = resolve;
    });
    return {
      // Settles once markCancelled is called, as a cancel takes the capture over.
      cancelled,
      markCancelled,
      // Sends each chunk to the recording, once its WAV file has opened.
      wav: new AudioUploadQueue((id, chunk) => sendAudioChunk(invoke, id, chunk)),
      // A cancel's microphone stop, waiting for the last samples.
      stopAtCancel: null as Promise<void> | null,
      // True until the WAV file has opened and, if the start was cancelled
      // meanwhile, its audio is saved; or until the start fails.
      backupOpening: false,
      // Set when the WAV file could not open or take all of the audio.
      saveFailed: false,
    };
  }

  let state: WidgetState = "idle";
  let currentSessionId: string | null = null;
  // Advanced as each dictation, import or retry starts and by every cancel.
  // Each one keeps its own number, so one that a cancel or a newer one
  // replaced stops its own late session instead of transcribing it, and its
  // late failure is only logged; it never stops, fails or resets the
  // recording that is current now.
  let operationId = 0;
  // Settles once the current session's events so far are handled.
  let sessionEventTail: Promise<void> = Promise.resolve();
  let liveTranscript = "";
  let streamTextToTarget = false;
  let targetWriteQueue: Promise<void> = Promise.resolve();
  let currentRecordingId: string | null = null;
  let lastFailedRecordingId: string | null = null;
  // The current capture's audio. A capture cancelled before its backup file
  // opened keeps its own, and saves it once the file opens.
  let captureAudio = newCaptureAudio();
  // Settles once the latest start's recording_begin has answered and, if that
  // start was cancelled meanwhile, its file is closed. The next start opens
  // its file only then: the app closes every file left open as it opens a new
  // one, so an earlier begin answering later would close the newer file.
  let backupOpened: Promise<void> = Promise.resolve();
  // Settles once every recording_finish called so far has answered. A cancel
  // can return the pill to idle while a transcript is still being saved, and
  // runOnceIdle's task (the update installing) must not close the app first.
  let recordingsFinishing: Promise<void> = Promise.resolve();
  // Set while a stop waits for the microphone's last samples; whatever
  // finishes the recording waits for them too, so they are saved and sent.
  // It never rejects: it settles once a failed stop has set captureStopError.
  let captureStopping: Promise<void> | null = null;
  // Set when the microphone failed to stop for the current recording. The
  // recording then fails, keeping the audio it received, once its session is
  // ready; it is never transcribed.
  let captureStopError: unknown = null;
  let shouldPasteFinalTranscript = true;
  let pressToTalkHeld = false;
  // The start each shortcut is running, if any. A cancel ends it at once, so
  // the next press starts a new recording, and the start it cancelled, once
  // it finishes, sees it is no longer current and leaves that recording alone.
  // stopRequested: the toggle was pressed again while it started.
  let holdStart: object | null = null;
  let toggleStart: { stopRequested: boolean } | null = null;
  // Set while a task runOnceIdle started runs (the update installing), so no
  // dictation, import or retry starts that it would interrupt.
  let startsRefused = false;
  // runOnceIdle's tasks waiting for the current dictation to finish.
  let tasksWaitingForIdle: (() => void)[] = [];
  // Imports whose picker or file copy runs; runOnceIdle's task waits for them.
  let importsPicking = 0;

  function setState(next: WidgetState) {
    log(`setState ${state} -> ${next}`);
    state = next;
    deps.setState(next);
    startTasksWaitingForIdle();
  }

  function startTasksWaitingForIdle() {
    if (readyForIdleTasks()) for (const startTask of tasksWaitingForIdle.splice(0)) startTask();
  }

  function readyForIdleTasks() {
    return state === "idle" && importsPicking === 0;
  }

  // True, after telling the user why, while runOnceIdle's task runs.
  function refuseWhileStartsRefused(): boolean {
    if (startsRefused) deps.showToast("Installing the OpenWhisper update…");
    return startsRefused;
  }

  /**
   * Runs `task` once nothing is recording or transcribing: at once when idle,
   * otherwise as the current dictation, import or retry finishes. No new one
   * starts from then until `task` ends.
   */
  async function runOnceIdle<T>(task: () => Promise<T>): Promise<T> {
    await new Promise<void>((resolve) => {
      // Refused in the same step that sees idle, so nothing starts in between.
      const refuseStartsThenRun = () => {
        startsRefused = true;
        resolve();
      };
      if (readyForIdleTasks()) refuseStartsThenRun();
      else tasksWaitingForIdle.push(refuseStartsThenRun);
    });
    try {
      // A start cancelled while its backup file opened is idle already, but
      // still has its audio and metadata to save once the file opens.
      await backupOpened;
      await recordingsFinishing;
      return await task();
    } finally {
      startsRefused = false;
    }
  }

  // Read through a call, so a check after an await sees changes made meanwhile.
  function currentState(): WidgetState {
    return state;
  }

  // -------------------------------------------------------------------------
  // Transcription sessions
  // -------------------------------------------------------------------------
  // Starts a session. Only a Live dictation names its recording: the app then
  // streams that recording's audio to OpenAI, from its first chunk. `live` is
  // false when the app opened a Standard session all the same: Standard was
  // saved since, or the Live connection could not open. The saved recording is
  // then transcribed once it stops.
  async function openSession(recordingId?: string) {
    return (await invoke("worker_start_session", { recordingId })) as {
      session_id: string;
      live?: boolean;
    };
  }

  /** Stops a session; a failure (the session may already be gone) is only logged. */
  async function stopSession(sessionId: string) {
    await invoke("worker_stop_session", { sessionId }).catch((error) => {
      log(`stop session failed=${errorMessage(error)}`);
    });
  }

  // Keeps a Live session that is still opening from streaming the audio of a
  // recording that was cancelled or whose microphone failed. One already open
  // is stopped instead.
  function stopOpeningLiveAudio() {
    if (currentSessionId || !currentRecordingId) return;
    invoke("recording_stop_live", { recordingId: currentRecordingId }).catch((error) => {
      log(`stop live audio failed=${errorMessage(error)}`);
    });
  }

  // -------------------------------------------------------------------------
  // Recording audio
  // -------------------------------------------------------------------------
  function queueAudioChunk(audio: typeof captureAudio, buffer: ArrayBuffer) {
    // Sound that arrives after the capture was cleaned up is not kept.
    if (audio !== captureAudio) return;
    audio.wav.append(buffer);
  }

  // Stops a running capture once its last samples are queued. A microphone
  // that cannot stop cleanly is closed by endSession.
  async function stopCapture() {
    if (!capture.isActive()) return;
    await capture.stop().catch((error) => {
      log(`capture stop failed=${errorMessage(error)}`);
    });
  }

  // Waits until a capture's audio so far is in its recording's WAV file. A
  // failure is logged and noted for a cancel's message; the caller carries on.
  async function saveAudio(audio: typeof captureAudio, recordingId: string | null) {
    try {
      await audio.wav.drain();
      // The app answers each chunk as it queues it for the file, so only this
      // reports a failed write.
      if (recordingId) await invoke("recording_wait_until_saved", { recordingId });
    } catch (error) {
      audio.saveFailed = true;
      log(`recording append failed=${errorMessage(error)}`);
    }
  }

  // Writes a recording's final metadata; true once it is written. A failure
  // is only logged, and the recordings list is refreshed either way.
  async function finishRecording(recordingId: string, status: string, transcript: string, error: string) {
    let saved = true;
    const finishing = invoke("recording_finish", { recordingId, status, transcript, error });
    const answered = finishing.then(
      () => undefined,
      () => undefined,
    );
    recordingsFinishing = recordingsFinishing.then(() => answered);
    try {
      await finishing;
    } catch (finishError) {
      saved = false;
      log(`recording metadata update failed=${errorMessage(finishError)}`);
    }
    deps.recordingsChanged();
    return saved;
  }

  // True once the recording's metadata is written.
  async function finishCurrentRecording(status: string, transcript: string, error: string) {
    const recordingId = currentRecordingId;
    if (!recordingId) return false;
    currentRecordingId = null;
    return finishRecording(recordingId, status, transcript, error);
  }

  // The `current` check of the failure being reported now, if any.
  let failureBeingReported: (() => boolean) | null = null;

  // Reports a failure and returns the pill to idle. It stops once `current`
  // says a cancel or a newer recording took over, before or while this waited,
  // leaving the microphone, the backup and the pill to that one.
  async function failAndReset(error: unknown, current: () => boolean) {
    if (!current()) return;
    // A recording fails once: a second failure while the first is reported (a
    // command failing as its session reports an error) is only logged, so it
    // never replaces the first notice, which keeps the raw audio one click away.
    if (failureBeingReported?.()) {
      log(`failure already reported, also=${errorMessage(error)}`);
      return;
    }
    failureBeingReported = current;
    try {
      await stopCapture();
      if (!current()) return;
      // A failed write never replaces the failure being reported.
      await saveAudio(captureAudio, currentRecordingId);
      if (!current()) return;
      const message = errorMessage(error);
      const recordingId = currentRecordingId;
      if (recordingId) {
        lastFailedRecordingId = recordingId;
        await finishCurrentRecording("failed", "", message);
        if (!current()) return;
      }
      // Failures never open the menu or steal the flow: the pill briefly shows
      // a short notice in place, and the raw audio stays one click away.
      deps.showFailure(message, recordingId !== null);
      if (current()) endSession();
    } finally {
      if (failureBeingReported === current) failureBeingReported = null;
    }
  }

  // -------------------------------------------------------------------------
  // Start, stop and cancel
  // -------------------------------------------------------------------------
  async function startRecording() {
    const startupStartedAt = performance.now();
    log(`startRecording enter state=${state} held=${pressToTalkHeld} starting=${holdStart !== null}`);
    if (state !== "idle" || refuseWhileStartsRefused()) return;
    const op = ++operationId;
    // Settles this start's backupOpened; called on every way the start ends.
    let markBackupOpened = () => undefined as void;
    // Show the pill before anything is awaited, so it appears as the shortcut
    // is pressed. A missing key, when already known, shows only its toast.
    // The notice is cleared after, so a pill already showing one stays up.
    if (!deps.apiKeyKnownMissing()) setState("starting");
    deps.clearNotice();

    try {
      const settings = await deps.settings();
      // Cancelled or replaced meanwhile: the cancel already tidied up. A start
      // whose key was known missing leaves the pill idle, so runOnceIdle's
      // task may have begun meanwhile.
      if (op !== operationId || startsRefused) return;
      if (!settings.hasOpenaiApiKey) {
        deps.showToast("Set your OpenAI API key first (click arrow)");
        setState("idle");
        return;
      }
      const live = isLiveTranscription(settings.transcriptionModel);

      currentRecordingId = null;
      const audio = newCaptureAudio();
      captureAudio = audio;
      captureStopError = null;
      shouldPasteFinalTranscript = true;
      const earlierBackupOpened = backupOpened;
      // Settles only after the earlier start's, so a start that fails before
      // opening its file never lets the next one open before an older one.
      backupOpened = new Promise((resolve) => {
        markBackupOpened = () => {
          audio.backupOpening = false;
          resolve(earlierBackupOpened);
        };
      });
      audio.backupOpening = true;

      // The microphone starts first, so words said right after the shortcut
      // are kept. The paste target is locked at once, alongside it; its
      // failure is reported below, unless capture fails first.
      const pasteTarget = invoke("capture_paste_target");
      pasteTarget.catch(() => undefined);
      // Capture is deliberately attached before the backup file, the session
      // or any network startup. Its opening chunks wait until those are ready.
      // A cancel ends the wait, so a microphone that never opens or stops holds
      // up neither the next recording's backup file nor runOnceIdle's task.
      await Promise.race([
        capture.start((chunk) => queueAudioChunk(audio, chunk)),
        audio.cancelled,
      ]);
      // Cancelled while the microphone was opening: the pill and the meter may
      // now be a newer recording's. Only the backup is left to save, below.
      if (op === operationId) {
        setState("recording");
        deps.startMeter();
        log(`capture ready startup_ms=${Math.round(performance.now() - startupStartedAt)}`);

        // A hold shortcut may be released, or a toggle shortcut may be pressed
        // again, while microphone permission/capture is still starting. From
        // here on the shortcut handlers stop the recording themselves.
        if ((holdStart && !pressToTalkHeld) || toggleStart?.stopRequested) {
          await Promise.race([stopRecording(), audio.cancelled]);
        }
      }

      // The backup opens while the paste target is still being locked.
      await earlierBackupOpened;
      const backupId = (await invoke("recording_begin", {
        name: `Recording ${new Date().toLocaleString()}`,
        live,
      }).catch((error) => {
        audio.saveFailed = true;
        throw error;
      })) as string;
      try {
        if (op !== operationId) {
          // Cancelled while the microphone or the file was opening; the cancel
          // already tidied up, and a new recording may have started since. A
          // cancelled recording neither waits for nor reports the paste target.
          await audio.stopAtCancel;
          audio.wav.attach(backupId);
          await saveAudio(audio, backupId);
          await finishRecording(backupId, "cancelled", "", "Cancelled by user");
          return;
        }
        currentRecordingId = backupId;
        audio.wav.attach(backupId);
      } finally {
        markBackupOpened();
      }

      // The backup was handed over first, so a paste target failure still
      // finishes it with the audio captured so far.
      await pasteTarget;
      // Cancelled while the paste target was locking; the cancel already
      // finished the backup, so no session opens.
      if (op !== operationId) return;
      // The microphone failed to stop while this started: no session opens.
      if (captureStopError) throw captureStopError;
      // Live text can arrive before the session's id does. Its events wait for
      // the id; a start that ends without one drops them in endSession.
      let markSessionKnown = () => undefined as void;
      sessionEventTail = new Promise((resolve) => {
        markSessionKnown = resolve;
      });
      const session = await openSession(live ? backupId : undefined);
      const sessionId = session.session_id;
      if (op !== operationId) {
        // Cancelled while the session was starting; the cancel already tidied up.
        await stopSession(sessionId);
        return;
      }
      currentSessionId = sessionId;
      liveTranscript = "";
      streamTextToTarget = live && session.live !== false;
      targetWriteQueue = Promise.resolve();
      markSessionKnown();
      log(`session ready startup_ms=${Math.round(performance.now() - startupStartedAt)}`);

      if (currentState() === "transcribing") {
        // A stop still waiting for the microphone finalizes once it has its
        // last samples.
        if (captureStopping) return;
        await finalizeRecording(sessionId);
        return;
      }
      log(`startRecording ready session=${currentSessionId ?? "none"} held=${pressToTalkHeld}`);
    } catch (err) {
      // A start that failed before its backup file opened never handed it
      // over; the next start must not wait on it.
      markBackupOpened();
      log(`startRecording error=${errorMessage(err)}`);
      // Unless a cancel already tidied this recording up: the microphone and
      // backup may now be a newer recording's.
      await failAndReset(err, () => op === operationId);
    }
  }

  async function stopRecording() {
    log(`stopRecording enter state=${state} session=${currentSessionId ?? "none"}`);
    if (state !== "recording") return;
    setState("transcribing");
    deps.stopMeter();
    const op = operationId;

    const stopping = (async () => {
      try {
        if (capture.isActive()) await capture.stop();
      } catch (error) {
        log(`capture stop error=${errorMessage(error)}`);
        // Fails the recording below, once its session is ready.
        if (op === operationId) {
          captureStopError = error;
          // The microphone is released now, not once the session is ready,
          // and no audio goes to a session this recording never uses. The
          // audio already received is still saved.
          capture.discard();
          stopOpeningLiveAudio();
        }
      }
    })();
    captureStopping = stopping;
    try {
      await stopping;
    } finally {
      if (captureStopping === stopping) captureStopping = null;
    }

    // A cancel meanwhile already tidied up; the session may now be a newer one.
    if (op !== operationId) return;
    if (currentSessionId) await finalizeRecording(currentSessionId);
  }

  // Finalizes a microphone recording once its microphone has stopped cleanly
  // and its audio so far is all sent.
  function finalizeRecording(sessionId: string) {
    const audio = captureAudio;
    return finalizeSessionAudio(sessionId, async () => {
      if (captureStopError) throw captureStopError;
      await audio.wav.drain();
    });
  }

  // Asks the app to transcribe the current recording with its session, after
  // `prepare`; the result arrives as the session's last event. A failure stops
  // the session and fails the recording, unless a cancel, a newer recording
  // or the session's own end took it over meanwhile; then that one finishes it.
  async function finalizeSessionAudio(sessionId: string, prepare?: () => Promise<void>) {
    const op = operationId;
    const owned = () => op === operationId && currentSessionId === sessionId;
    try {
      await prepare?.();
      if (!owned()) return;
      // The app fails this when the backup could not all be written, and
      // transcribes the backup with Standard when the Live text cannot be had.
      await invoke("worker_finalize_session_audio", {
        sessionId,
        recordingId: currentRecordingId,
      });
      log(`finalized session=${sessionId}`);
    } catch (err) {
      log(`finalize error=${errorMessage(err)}`);
      // Cancel answers at once, so a cancelled session's last request can
      // still fail here; the cancel handles it.
      if (!owned()) return;
      // The app keeps the session, and a Live session its connection, until
      // it is stopped. failAndReset checks again that this still owns it.
      await stopSession(sessionId);
      await failAndReset(err, owned);
    }
  }

  // A cancel still stopping its recording; a second press joins it, so it
  // never returns the pill to idle while the first can still tidy up a newer
  // recording.
  let cancelling: Promise<void> | null = null;

  function cancelTranscription(): Promise<void> {
    cancelling ??= cancelOnce().finally(() => {
      cancelling = null;
    });
    return cancelling;
  }

  async function cancelOnce() {
    operationId += 1;
    holdStart = null;
    toggleStart = null;
    const audio = captureAudio;
    // The microphone's last samples are saved with the recording, and none of
    // them go to the stopping session. A backup still opening saves them once
    // it opens. A microphone that does not stop never holds up the cancel.
    stopOpeningLiveAudio();
    deps.stopMeter();
    audio.stopAtCancel = Promise.race([
      captureStopping ?? stopCapture(),
      new Promise<void>((resolve) => setTimeout(resolve, CANCEL_STOP_LIMIT_MS)),
    ]);
    audio.markCancelled();
    const sessionId = currentSessionId;
    // The session stops being this recording's at once, so a result that
    // arrives while it stops is not pasted or copied.
    currentSessionId = null;
    if (sessionId) await stopSession(sessionId);
    await audio.stopAtCancel;
    // Capture has stopped; let its last pieces reach the backup before closing
    // it. A failed write still lets the cancel finish.
    await saveAudio(audio, currentRecordingId);
    await finishCurrentRecording("cancelled", "", "Cancelled by user");
    endSession();
    if (audio.backupOpening) {
      deps.showToast("Transcription cancelled. Its audio is still being saved.", 4000);
      // A newer dictation may run by then, so this names the cancelled one.
      void backupOpened.then(() => {
        deps.showToast(
          audio.saveFailed
            ? "The cancelled dictation's audio could not all be saved."
            : "The cancelled dictation's audio is saved.",
          4000,
        );
      });
      return;
    }
    deps.showToast(
      audio.saveFailed
        ? "Transcription cancelled. Its audio could not all be saved."
        : "Transcription cancelled. Raw audio is still saved.",
      4000,
    );
  }

  // -------------------------------------------------------------------------
  // Saved audio: imported files and retries
  // -------------------------------------------------------------------------
  // Imports and retries wait for the controller; true when it is busy, after
  // telling the user so.
  function refuseWhileBusy(): boolean {
    if (refuseWhileStartsRefused()) return true;
    if (state === "idle") return false;
    deps.showToast("Finish the current recording first");
    return true;
  }

  // Takes the idle controller for an import or a retry and returns its
  // operation. The pill shows it transcribing at once, so nothing else starts
  // and the pill can cancel it, even while a retry still reads its settings.
  function beginStoredAudio(): number {
    operationId += 1;
    deps.clearNotice();
    setState("transcribing");
    return operationId;
  }

  async function transcribeImportedFile() {
    if (refuseWhileBusy()) return;
    // Set once the import reserves the controller; until then it owns none of
    // the current recording's state.
    let op: number | null = null;
    let picking = true;
    importsPicking += 1;
    try {
      const settings = await deps.settings();
      if (!settings.hasOpenaiApiKey) {
        throw new Error("Set your OpenAI API key before importing audio");
      }
      // The native picker hands the path to the app, which copies the file
      // from disk; the audio never passes through this window.
      const importedId = (await invoke("recording_import")) as string | null;
      if (!importedId) return;
      // Handed straight on: refused below only while something else runs,
      // which starts the waiting tasks itself as it ends.
      picking = false;
      importsPicking -= 1;
      if (refuseWhileBusy()) return;
      op = beginStoredAudio();
      await transcribeStoredAudio(importedId, op);
    } catch (error) {
      if (op === null) {
        // The picker or the copy failed before the import started; a
        // dictation may have started meanwhile, and stays untouched.
        const message = errorMessage(error);
        log(`import error=${message}`);
        if (currentState() === "idle") deps.showFailure(message, false);
        else deps.showToast(message);
        return;
      }
      await failStoredAudio(op, error);
    } finally {
      if (picking) {
        importsPicking -= 1;
        startTasksWaitingForIdle();
      }
    }
  }

  async function retranscribeRecording(recordingId: string) {
    if (refuseWhileBusy()) return;
    const op = beginStoredAudio();
    try {
      const settings = await deps.settings();
      // Cancelled while the settings were read; the cancel already tidied up.
      if (op !== operationId) return;
      if (!settings.hasOpenaiApiKey) {
        throw new Error("Set your OpenAI API key before transcribing saved audio");
      }
      await transcribeStoredAudio(recordingId, op);
    } catch (error) {
      await failStoredAudio(op, error);
    }
  }

  // Reports a failed import or retry, unless a cancel replaced it; then the
  // failure is expected, and the controller may hold a newer recording.
  async function failStoredAudio(op: number, error: unknown) {
    if (op !== operationId) {
      log(`saved audio error after cancel=${errorMessage(error)}`);
      return;
    }
    await failAndReset(error, () => op === operationId);
  }

  // Transcribes a saved recording with a new Standard session; the app reads
  // the file from disk, so the audio never loads into this window.
  async function transcribeStoredAudio(recordingId: string, op: number) {
    currentRecordingId = recordingId;
    lastFailedRecordingId = null;
    shouldPasteFinalTranscript = false;
    targetWriteQueue = Promise.resolve();
    deps.closeMenu();

    // Saved audio is always transcribed with Standard, so no Live
    // connection is opened even when Live is selected.
    const { session_id: sessionId } = await openSession();
    if (op !== operationId) {
      // Cancelled while the session was starting; the cancel already tidied up.
      await stopSession(sessionId);
      return;
    }
    currentSessionId = sessionId;
    liveTranscript = "";
    await finalizeSessionAudio(sessionId);
  }

  function endSession() {
    log(`endSession state=${state} session=${currentSessionId ?? "none"}`);
    deps.stopMeter();
    capture.discard();
    // A stop still stuck here is never taken for the next recording's.
    captureStopping = null;
    currentSessionId = null;
    // The next session's events never wait for one of this session's, such as
    // a cancelled dictation's failure still being saved.
    sessionEventTail = Promise.resolve();
    captureAudio = newCaptureAudio();
    liveTranscript = "";
    deps.clearTranscript();
    streamTextToTarget = false;
    setState("idle");
  }

  // -------------------------------------------------------------------------
  // Session events: the app pushes live text, warnings and the result as
  // they happen. A session's events are handled one at a time, in the order
  // they arrive.
  // -------------------------------------------------------------------------
  function queueSessionWork(work: () => Promise<void>): Promise<void> {
    sessionEventTail = sessionEventTail.then(work).catch((error) => {
      log(`session event failed=${errorMessage(error)}`);
    });
    return sessionEventTail;
  }

  // A final or error event is a session's last one: it ends the dictation.
  async function handleSessionEvent(message: WorkerSessionEvent) {
    const { session_id: sessionId, event } = message;
    if (!currentSessionId || sessionId !== currentSessionId) return;
    const owned = () => currentSessionId === sessionId;
    try {
      if (event.type === "final") {
        deps.showTranscript(event.text, true);
        await completeSession(sessionId, event.text.trim());
      } else if (event.type === "error") {
        await failAndReset(event.text, owned);
      } else if (event.type === "warning") {
        deps.showToast(event.text, 8000);
      } else {
        showLiveText(event.text);
      }
    } catch (error) {
      const text = errorMessage(error, "Could not finish the transcription");
      log(`session event failed=${text}`);
      const last = event.type === "final" || event.type === "error";
      if (last && (state === "recording" || state === "transcribing")) {
        await failAndReset(text, owned);
      }
    }
  }

  function showLiveText(text: string) {
    liveTranscript += text;
    deps.showTranscript(liveTranscript, false);
    if (!streamTextToTarget) return;
    // A piece still queued when its session is cancelled is never typed
    // into the field a later recording locked.
    const sessionId = currentSessionId;
    targetWriteQueue = targetWriteQueue.then(async () => {
      if (!streamTextToTarget || currentSessionId !== sessionId) return;
      // The native side checks the field before each piece. Once it stops
      // (field changed, cursor moved, password field), the final text is
      // pasted without deleting what the user did.
      const write = (await invoke("type_to_target", { text })) as TargetWrite;
      if (currentSessionId !== sessionId) return;
      if (write.outcome !== "typed") {
        streamTextToTarget = false;
        log(`live target typing stopped reason=${write.reason ?? "unknown"}`);
      }
    }).catch((err) => {
      log(`live target write failed=${errorMessage(err)}`);
    });
  }

  async function completeSession(sessionId: string, transcript: string) {
    // A cancel (or a new recording) while this waits takes the session over;
    // then nothing more is written, recorded or cleaned up here.
    const owned = () => currentSessionId === sessionId;
    // The app ends an empty transcript as no audio, but text it keeps (a lone
    // U+FEFF) can still trim to nothing here; it ends the same way, so the
    // recording is marked failed and Transcribe can retry it.
    if (!transcript) return failAndReset(audioRules.no_audio_message, owned);
    // Saved before it is copied or pasted, so a delivery error never turns a
    // paid transcription into a failed recording.
    await deliverFinalTranscript({
      invoke,
      transcript,
      paste: shouldPasteFinalTranscript,
      owned,
      saveRecording: (saved) => finishCurrentRecording("complete", saved, ""),
      liveTypingDone: () => targetWriteQueue,
      notify: deps.showToast,
      log,
    });
    if (owned()) endSession();
  }

  // -------------------------------------------------------------------------
  // Shortcuts
  // -------------------------------------------------------------------------
  async function toggleRecording() {
    // A second press while the microphone is still opening stops the recording
    // as soon as it starts (and a third press keeps it going after all).
    if (toggleStart && (state === "idle" || state === "starting")) {
      toggleStart.stopRequested = !toggleStart.stopRequested;
      return;
    }
    if (state === "idle") {
      const start = { stopRequested: false };
      toggleStart = start;
      try {
        await startRecording();
      } finally {
        if (toggleStart === start) toggleStart = null;
      }
    } else if (state === "recording") {
      await stopRecording();
    }
  }

  async function pressToTalkStart() {
    log(`pressToTalkStart event state=${state} held=${pressToTalkHeld} starting=${holdStart !== null}`);
    pressToTalkHeld = true;
    if (state !== "idle" || holdStart) return;

    const start = {};
    holdStart = start;
    try {
      await startRecording();
    } finally {
      if (holdStart === start) holdStart = null;
    }
  }

  async function pressToTalkStop() {
    log(`pressToTalkStop event state=${state} held=${pressToTalkHeld} starting=${holdStart !== null}`);
    pressToTalkHeld = false;
    if (state === "recording") {
      await stopRecording();
    }
  }

  // Native end-to-end smoke run for development builds. It deliberately uses
  // the same Tauri commands, session events, and target-field streaming as a
  // microphone recording; only the PCM source is deterministic test audio.
  async function runRealtimeSmoke(chunks: string[], intervalMs = 100) {
    if (state !== "idle") throw new Error(`Cannot start smoke test while state=${state}`);
    const settings = await deps.settings();
    if (!isLiveTranscription(settings.transcriptionModel)) {
      throw new Error("Choose Live transcription before the realtime smoke test");
    }
    await invoke("capture_paste_target");
    const recordingId = (await invoke("recording_begin", {
      name: "Realtime smoke test",
      live: true,
    })) as string;
    let sessionId: string | null = null;
    try {
      const session = await openSession(recordingId);
      sessionId = session.session_id;
      if (session.live === false) {
        throw new Error("The Live connection could not open; see the debug log");
      }
      currentSessionId = sessionId;
      liveTranscript = "";
      streamTextToTarget = true;
      targetWriteQueue = Promise.resolve();
      setState("recording");
      for (const chunkBase64 of chunks) {
        // The test audio arrives as base64 text; the app sends raw bytes.
        const chunk = Uint8Array.from(atob(chunkBase64), (char) => char.charCodeAt(0));
        await sendAudioChunk(invoke, recordingId, chunk);
        await new Promise((resolve) => setTimeout(resolve, intervalMs));
      }
      setState("transcribing");
      // Closing the recording ends the session's audio. The finalize does not
      // name it, so a Live failure fails the run instead of falling back to Standard.
      await finishRecording(recordingId, "saved", "", "");
      await invoke("worker_finalize_session_audio", { sessionId });
    } catch (error) {
      if (sessionId) await stopSession(sessionId);
      await finishRecording(recordingId, "failed", "", errorMessage(error));
      // A cancel meanwhile already reset the pill, which may now show a newer dictation.
      if (sessionId && currentSessionId === sessionId) endSession();
      throw error;
    }
  }

  return {
    get state(): WidgetState {
      return state;
    },
    /** The recording being made or transcribed now, if any. */
    get currentRecordingId(): string | null {
      return currentRecordingId;
    },
    /** The last recording whose transcription failed, kept to open its audio. */
    get lastFailedRecordingId(): string | null {
      return lastFailedRecordingId;
    },
    runOnceIdle,
    toggleRecording,
    stopRecording,
    cancelTranscription,
    pressToTalkStart,
    pressToTalkStop,
    transcribeImportedFile,
    retranscribeRecording,
    /** Queues a pushed session event; resolves once it has been handled. */
    receiveSessionEvent: (message: WorkerSessionEvent) =>
      queueSessionWork(() => handleSessionEvent(message)),
    runRealtimeSmoke,
  };
}
