import audioRules from "../../../packages/protocol/audio-rules.json";
import { errorMessage } from "./error-message";
import { isLiveTranscription, type TranscriptionModel } from "./models";
import { AudioUploadQueue, sendAudioChunk, type Invoke } from "./recording-pipeline";
import { deliverFinalTranscript, type TargetWrite } from "./target-write";

// A final or error event's transcript or error is saved with its recording
// before it is sent; `saved` is false when that failed.
export type TranscriptEvent = { type: "partial" | "final" | "warning" | "error"; text: string; saved?: boolean };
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
  showFailure: (message: string, recordingId: string | null) => void;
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

  // One dictation, import or retry: its audio, recording, session and result.
  // `paste` is false for saved audio, whose transcript is only copied.
  function newDictation(paste: boolean) {
    let markCancelled = () => undefined as void;
    const cancelled = new Promise<void>((resolve) => {
      markCancelled = resolve;
    });
    return {
      paste,
      sessionId: null as string | null,
      recordingId: null as string | null,
      // Set first by a cancel: nothing of it is pasted, typed or reported after.
      cancelRequested: false,
      // Settles once markCancelled is called, as a cancel takes the capture over.
      cancelled,
      markCancelled,
      // Sends each chunk to the recording, once its WAV file has opened.
      wav: new AudioUploadQueue((id, chunk) => sendAudioChunk(invoke, id, chunk)),
      // Set while Stop waits for the microphone's last samples, which whatever
      // finishes the recording waits for too. It never rejects.
      stopping: null as Promise<void> | null,
      // Set when the microphone failed to stop: the recording then fails once
      // its session is ready, keeping its audio, and is never transcribed.
      stopError: null as unknown,
      // A cancel's microphone stop, waiting for the last samples.
      stopAtCancel: null as Promise<void> | null,
      // Set until startCaptureAndBackup ends: the WAV file has opened and, if
      // the start was cancelled meanwhile, its audio is saved, or the start
      // failed. It never rejects.
      backupOpening: null as Promise<void> | null,
      // Set when the WAV file could not open or take all of the audio.
      saveFailed: false,
      // Settles once its session's events so far are handled.
      events: Promise.resolve(),
      // Settles once worker_finalize_session_audio has answered, after its
      // session saved and sent its transcript. It never rejects.
      finalizing: Promise.resolve(),
      liveTranscript: "",
      // True while Live text is typed into the locked field, as liveTyping.
      typeLive: false,
      liveTyping: Promise.resolve(),
      failing: false,
    };
  }
  type Dictation = ReturnType<typeof newDictation>;

  let state: WidgetState = "idle";
  // The dictation running now, until endSession; a cancelled one stays, so its
  // microphone's last samples are saved. One that a cancel or a newer one
  // replaced stops its late session and only logs its late failure.
  let current: Dictation | null = null;
  // Settles once every capture's backup file has opened (a cancelled one's
  // audio saved) and every recording_finish called so far has answered. A
  // cancel can return the pill to idle while a backup still opens or a
  // recording is still being saved, and runOnceIdle's task (the update
  // installing) must not close the app first. A transcript the app saves
  // itself is saved before its session ends: the cancel waits for it.
  let recordingsSaving: Promise<unknown> = Promise.resolve();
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
      await recordingsSaving;
      return await task();
    } finally {
      startsRefused = false;
    }
  }

  // Read through a call, so a check after an await sees changes made meanwhile.
  function currentState(): WidgetState {
    return state;
  }

  // True while `d` runs and no cancel or newer one has taken over.
  function isCurrent(d: Dictation) {
    return current === d && !d.cancelRequested;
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

  /**
   * Stops a session; false, after logging why, when it could not, such as
   * when it already ended with its result.
   */
  async function stopSession(sessionId: string): Promise<boolean> {
    return invoke("worker_stop_session", { sessionId }).then(
      () => true,
      (error) => {
        log(`stop session failed=${errorMessage(error)}`);
        return false;
      },
    );
  }

  // Keeps a Live session that is still opening from streaming the audio of a
  // recording that was cancelled or whose microphone failed. One already open
  // is stopped instead.
  function stopOpeningLiveAudio(d: Dictation) {
    if (d.sessionId || !d.recordingId) return;
    invoke("recording_stop_live", { recordingId: d.recordingId }).catch((error) => {
      log(`stop live audio failed=${errorMessage(error)}`);
    });
  }

  // -------------------------------------------------------------------------
  // Recording audio
  // -------------------------------------------------------------------------
  function queueAudioChunk(d: Dictation, buffer: ArrayBuffer) {
    // Sound after the capture was cleaned up is not kept; a cancelled one's is.
    if (current !== d) return;
    d.wav.append(buffer);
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
  async function saveAudio(d: Dictation, recordingId = d.recordingId) {
    try {
      await d.wav.drain();
      // The app answers each chunk as it queues it for the file, so only this
      // reports a failed write.
      if (recordingId) await invoke("recording_wait_until_saved", { recordingId });
    } catch (error) {
      d.saveFailed = true;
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
    recordingsSaving = recordingsSaving.then(() => answered);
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
  async function finishCurrentRecording(d: Dictation, status: string, transcript: string, error: string) {
    const recordingId = d.recordingId;
    if (!recordingId) return false;
    d.recordingId = null;
    return finishRecording(recordingId, status, transcript, error);
  }

  // Reports `d`'s failure and returns the pill to idle. It stops once a cancel
  // or a newer recording took over, before or while this waited, leaving the
  // microphone, the backup and the pill to that one. `saved` says the app
  // already saved the failure with the recording.
  async function failAndReset(d: Dictation, error: unknown, saved = false) {
    if (!isCurrent(d)) return;
    // A recording fails once: a second failure while the first is reported (a
    // command failing as its session reports an error) is only logged, so it
    // never replaces the first notice, which keeps the raw audio one click away.
    if (d.failing) {
      log(`failure already reported, also=${errorMessage(error)}`);
      return;
    }
    d.failing = true;
    try {
      await stopCapture();
      if (!isCurrent(d)) return;
      // A failed write never replaces the failure being reported.
      await saveAudio(d);
      if (!isCurrent(d)) return;
      const message = errorMessage(error);
      const recordingId = d.recordingId;
      if (saved) {
        d.recordingId = null;
        deps.recordingsChanged();
      } else if (recordingId) {
        await finishCurrentRecording(d, "failed", "", message);
        if (!isCurrent(d)) return;
      }
      // Failures never open the menu or steal the flow: the pill briefly shows
      // a short notice in place, and the raw audio stays one click away.
      deps.showFailure(message, recordingId);
      if (isCurrent(d)) endSession();
    } finally {
      d.failing = false;
    }
  }

  // -------------------------------------------------------------------------
  // Start, stop and cancel
  // -------------------------------------------------------------------------
  async function startRecording() {
    const startupStartedAt = performance.now();
    log(`startRecording enter state=${state} held=${pressToTalkHeld} starting=${holdStart !== null}`);
    if (state !== "idle" || refuseWhileStartsRefused()) return;
    const d = newDictation(true);
    current = d;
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
      if (!isCurrent(d) || startsRefused) return;
      if (!settings.hasOpenaiApiKey) {
        deps.showToast("Set your OpenAI API key first (click arrow)");
        setState("idle");
        return;
      }
      const live = isLiveTranscription(settings.transcriptionModel);

      // The microphone starts first, so words said right after the shortcut
      // are kept. The paste target is locked at once, alongside it; its
      // failure is reported below, unless capture fails first.
      const pasteTarget = invoke("capture_paste_target");
      pasteTarget.catch(() => undefined);
      const backup = startCaptureAndBackup(d, live, startupStartedAt);
      // A failed start is reported below; the cancel's notice and
      // runOnceIdle's task only wait for the backup's attempt to end.
      d.backupOpening = backup.catch(() => undefined).then(() => {
        d.backupOpening = null;
      });
      recordingsSaving = Promise.all([recordingsSaving, d.backupOpening]);
      const backupId = await backup;
      // Cancelled while the microphone or the file was opening: the backup
      // saved its audio, and a new recording may have started since.
      if (!backupId) return;

      // The backup was handed over first, so a paste target failure still
      // finishes it with the audio captured so far.
      await pasteTarget;
      // Cancelled while the paste target was locking; the cancel already
      // finished the backup, so no session opens.
      if (!isCurrent(d)) return;
      // The microphone failed to stop while this started: no session opens.
      if (d.stopError) throw d.stopError;
      // Live text can arrive before the session's id does. Its events wait for
      // the id; a start that ends without one drops them with the dictation.
      let markSessionKnown = () => undefined as void;
      d.events = new Promise((resolve) => {
        markSessionKnown = resolve;
      });
      const session = await openSession(live ? backupId : undefined);
      const sessionId = session.session_id;
      if (!isCurrent(d)) {
        // Cancelled while the session was starting; the cancel already tidied up.
        await stopSession(sessionId);
        return;
      }
      d.sessionId = sessionId;
      d.typeLive = live && session.live !== false;
      markSessionKnown();
      log(`session ready startup_ms=${Math.round(performance.now() - startupStartedAt)}`);
      log(`startRecording ready session=${sessionId} held=${pressToTalkHeld}`);
      await finalizeOnceStopped(d);
    } catch (err) {
      log(`startRecording error=${errorMessage(err)}`);
      // Unless a cancel already tidied this recording up: the microphone and
      // backup may now be a newer recording's.
      await failAndReset(d, err);
    }
  }

  // Opens a start's microphone, then its backup WAV file, and hands the file
  // to the recording: returns its id. A start cancelled meanwhile instead
  // saves its audio to the file, marks it cancelled and returns null. Throws
  // when the microphone or the file cannot open.
  async function startCaptureAndBackup(d: Dictation, live: boolean, startupStartedAt: number) {
    // Capture is deliberately attached before the backup file, the session
    // or any network startup. Its opening chunks wait until those are ready.
    // A cancel ends the wait, so a microphone that never opens or stops holds
    // up neither the next recording's backup file nor runOnceIdle's task.
    await Promise.race([
      capture.start((chunk) => queueAudioChunk(d, chunk)),
      d.cancelled,
    ]);
    // Cancelled while the microphone was opening: the pill and the meter may
    // now be a newer recording's. Only the backup is left to save, below.
    if (isCurrent(d)) {
      setState("recording");
      deps.startMeter();
      log(`capture ready startup_ms=${Math.round(performance.now() - startupStartedAt)}`);

      // A hold shortcut may be released, or a toggle shortcut may be pressed
      // again, while microphone permission/capture is still starting. From
      // here on the shortcut handlers stop the recording themselves.
      if ((holdStart && !pressToTalkHeld) || toggleStart?.stopRequested) {
        await Promise.race([stopRecording(), d.cancelled]);
      }
    }

    // The backup opens while the paste target is still being locked.
    const backupId = (await invoke("recording_begin", {
      name: `Recording ${new Date().toLocaleString()}`,
      live,
    }).catch((error) => {
      d.saveFailed = true;
      throw error;
    })) as string;
    if (isCurrent(d)) {
      d.recordingId = backupId;
      d.wav.attach(backupId);
      return backupId;
    }
    // Cancelled while the microphone or the file was opening; the cancel
    // already tidied up, and a new recording may have started since. A
    // cancelled recording neither waits for nor reports the paste target.
    await d.stopAtCancel;
    d.wav.attach(backupId);
    await saveAudio(d, backupId);
    await finishRecording(backupId, "cancelled", "", "Cancelled by user");
    return null;
  }

  async function stopRecording() {
    const d = current;
    log(`stopRecording enter state=${state} session=${d?.sessionId ?? "none"}`);
    if (state !== "recording" || !d) return;
    setState("transcribing");
    deps.stopMeter();

    d.stopping = (async () => {
      try {
        if (capture.isActive()) await capture.stop();
      } catch (error) {
        log(`capture stop error=${errorMessage(error)}`);
        // Fails the recording below, once its session is ready.
        d.stopError = error;
        if (isCurrent(d)) {
          // The microphone is released now, not once the session is ready,
          // and no audio goes to a session this recording never uses. The
          // audio already received is still saved.
          capture.discard();
          stopOpeningLiveAudio(d);
        }
      }
    })();
    await d.stopping;
    d.stopping = null;
    await finalizeOnceStopped(d);
  }

  // Finalizes a stopped recording once its session is ready and its microphone
  // has stopped: startup and Stop both call this, and the second finalizes. A
  // failed stop fails it instead; a cancel or failure meanwhile tidied up.
  function finalizeOnceStopped(d: Dictation) {
    if (!isCurrent(d) || !d.sessionId || state !== "transcribing" || d.stopping) return;
    return finalizeSessionAudio(d, d.sessionId, async () => {
      if (d.stopError) throw d.stopError;
      await d.wav.drain();
    });
  }

  // Asks the app to transcribe `d`'s recording with its session, after
  // `prepare`; the result arrives as the session's last event. A failure stops
  // the session and fails the recording, unless a cancel, a newer recording
  // or the session's own end took it over meanwhile; then that one finishes it.
  async function finalizeSessionAudio(d: Dictation, sessionId: string, prepare?: () => Promise<void>) {
    try {
      await prepare?.();
      if (!isCurrent(d)) return;
      // The app fails this when the backup could not all be written, and
      // transcribes the backup with Standard when the Live text cannot be had.
      const finalizing = invoke("worker_finalize_session_audio", {
        sessionId,
        recordingId: d.recordingId,
      });
      d.finalizing = finalizing.then(
        () => undefined,
        () => undefined,
      );
      await finalizing;
      log(`finalized session=${sessionId}`);
    } catch (err) {
      log(`finalize error=${errorMessage(err)}`);
      // Cancel answers at once, so a cancelled session's last request can
      // still fail here; the cancel handles it.
      if (!isCurrent(d)) return;
      // The app keeps the session, and a Live session its connection, until
      // it is stopped. failAndReset checks again that this still owns it.
      await stopSession(sessionId);
      await failAndReset(d, err);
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
    // With nothing running, an empty dictation is cancelled the same way.
    const d = current ?? newDictation(false);
    // First, so a result arriving while the session stops is never pasted.
    d.cancelRequested = true;
    holdStart = null;
    toggleStart = null;
    // The microphone's last samples are saved with the recording, and none of
    // them go to the stopping session. A backup still opening saves them once
    // it opens. A microphone that does not stop never holds up the cancel.
    stopOpeningLiveAudio(d);
    deps.stopMeter();
    d.stopAtCancel = Promise.race([
      d.stopping ?? stopCapture(),
      new Promise<void>((resolve) => setTimeout(resolve, CANCEL_STOP_LIMIT_MS)),
    ]);
    d.markCancelled();
    // A session that already ended may still be saving its transcript, which
    // the app then keeps: the recording is marked cancelled only after.
    if (d.sessionId && !(await stopSession(d.sessionId))) await d.finalizing;
    await d.stopAtCancel;
    // Capture has stopped; let its last pieces reach the backup before closing
    // it. A failed write still lets the cancel finish.
    await saveAudio(d);
    await finishCurrentRecording(d, "cancelled", "", "Cancelled by user");
    endSession();
    if (d.backupOpening) {
      deps.showToast("Transcription cancelled. Its audio is still being saved.", 4000);
      // A newer dictation may run by then, so this names the cancelled one.
      void d.backupOpening.then(() => {
        deps.showToast(
          d.saveFailed
            ? "The cancelled dictation's audio could not all be saved."
            : "The cancelled dictation's audio is saved.",
          4000,
        );
      });
      return;
    }
    deps.showToast(
      d.saveFailed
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

  // Takes the idle controller for an import or a retry and returns it. The
  // pill shows it transcribing at once, so nothing else starts and the pill
  // can cancel it, even while a retry still reads its settings.
  function beginStoredAudio(): Dictation {
    const d = newDictation(false);
    current = d;
    deps.clearNotice();
    setState("transcribing");
    return d;
  }

  async function transcribeImportedFile() {
    if (refuseWhileBusy()) return;
    // Set once the import reserves the controller; until then it owns none of
    // the current recording's state.
    let d: Dictation | null = null;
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
      d = beginStoredAudio();
      await transcribeStoredAudio(d, importedId);
    } catch (error) {
      if (d === null) {
        // The picker or the copy failed before the import started; a
        // dictation may have started meanwhile, and stays untouched.
        const message = errorMessage(error);
        log(`import error=${message}`);
        if (currentState() === "idle") deps.showFailure(message, null);
        else deps.showToast(message);
        return;
      }
      await failStoredAudio(d, error);
    } finally {
      if (picking) {
        importsPicking -= 1;
        startTasksWaitingForIdle();
      }
    }
  }

  async function retranscribeRecording(recordingId: string) {
    if (refuseWhileBusy()) return;
    const d = beginStoredAudio();
    try {
      const settings = await deps.settings();
      // Cancelled while the settings were read; the cancel already tidied up.
      if (!isCurrent(d)) return;
      if (!settings.hasOpenaiApiKey) {
        throw new Error("Set your OpenAI API key before transcribing saved audio");
      }
      await transcribeStoredAudio(d, recordingId);
    } catch (error) {
      await failStoredAudio(d, error);
    }
  }

  // Reports a failed import or retry, unless a cancel replaced it; then the
  // failure is expected, and the controller may hold a newer recording.
  async function failStoredAudio(d: Dictation, error: unknown) {
    if (!isCurrent(d)) {
      log(`saved audio error after cancel=${errorMessage(error)}`);
      return;
    }
    await failAndReset(d, error);
  }

  // Transcribes a saved recording with a new Standard session; the app reads
  // the file from disk, so the audio never loads into this window.
  async function transcribeStoredAudio(d: Dictation, recordingId: string) {
    d.recordingId = recordingId;
    deps.closeMenu();

    // Saved audio is always transcribed with Standard, so no Live
    // connection is opened even when Live is selected.
    const { session_id: sessionId } = await openSession();
    if (!isCurrent(d)) {
      // Cancelled while the session was starting; the cancel already tidied up.
      await stopSession(sessionId);
      return;
    }
    d.sessionId = sessionId;
    await finalizeSessionAudio(d, sessionId);
  }

  // Ends the current dictation. The next one's events never wait for one of
  // this one's, such as a cancelled dictation's failure still being saved.
  function endSession() {
    log(`endSession state=${state} session=${current?.sessionId ?? "none"}`);
    deps.stopMeter();
    capture.discard();
    current = null;
    deps.clearTranscript();
    setState("idle");
  }

  // -------------------------------------------------------------------------
  // Session events: the app pushes live text, warnings and the result as
  // they happen. A session's events are handled one at a time, in the order
  // they arrive.
  // -------------------------------------------------------------------------
  /** Queues a pushed session event; resolves once it has been handled. */
  function receiveSessionEvent(message: WorkerSessionEvent): Promise<void> {
    const d = current;
    if (!d) return Promise.resolve();
    d.events = d.events.then(() => handleSessionEvent(d, message)).catch((error) => {
      log(`session event failed=${errorMessage(error)}`);
    });
    return d.events;
  }

  // A final or error event is a session's last one: it ends the dictation.
  async function handleSessionEvent(d: Dictation, message: WorkerSessionEvent) {
    const { session_id: sessionId, event } = message;
    if (sessionId !== d.sessionId || !isCurrent(d)) return;
    try {
      if (event.type === "final") {
        deps.showTranscript(event.text, true);
        await completeSession(d, event.text.trim(), event.saved === true);
      } else if (event.type === "error") {
        await failAndReset(d, event.text, event.saved === true);
      } else if (event.type === "warning") {
        deps.showToast(event.text, 8000);
      } else {
        showLiveText(d, event.text);
      }
    } catch (error) {
      const text = errorMessage(error, "Could not finish the transcription");
      log(`session event failed=${text}`);
      const last = event.type === "final" || event.type === "error";
      if (last && (state === "recording" || state === "transcribing")) {
        await failAndReset(d, text);
      }
    }
  }

  function showLiveText(d: Dictation, text: string) {
    d.liveTranscript += text;
    deps.showTranscript(d.liveTranscript, false);
    if (!d.typeLive) return;
    // A piece still queued when its dictation is cancelled is never typed
    // into the field a later recording locked.
    d.liveTyping = d.liveTyping.then(async () => {
      if (!d.typeLive || !isCurrent(d)) return;
      // The native side checks the field before each piece. Once it stops
      // (field changed, cursor moved, password field), the final text is
      // pasted without deleting what the user did.
      const write = (await invoke("type_to_target", { text })) as TargetWrite;
      if (!isCurrent(d)) return;
      if (write.outcome !== "typed") {
        d.typeLive = false;
        log(`live target typing stopped reason=${write.reason ?? "unknown"}`);
      }
    }).catch((err) => {
      log(`live target write failed=${errorMessage(err)}`);
    });
  }

  async function completeSession(d: Dictation, transcript: string, saved: boolean) {
    // A cancel (or a new recording) while this waits takes the session over;
    // then nothing more is written, recorded or cleaned up here.
    // The app ends an empty transcript as no audio, but text it keeps (a lone
    // U+FEFF) can still trim to nothing here; it ends the same way, so the
    // recording is marked failed and Transcribe can retry it.
    if (!transcript) return failAndReset(d, audioRules.no_audio_message);
    // The app saved it with its recording before sending it, so a delivery
    // error never turns a paid transcription into a failed recording, and a
    // late cancel never marks it cancelled.
    d.recordingId = null;
    deps.recordingsChanged();
    await deliverFinalTranscript({
      invoke,
      transcript,
      paste: d.paste,
      owned: () => isCurrent(d),
      saved,
      liveTypingDone: () => d.liveTyping,
      notify: deps.showToast,
      log,
    });
    if (isCurrent(d)) endSession();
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

  return {
    get state(): WidgetState {
      return state;
    },
    /** The recording being made or transcribed now, if any. */
    get currentRecordingId(): string | null {
      return current?.recordingId ?? null;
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
    receiveSessionEvent,
  };
}
