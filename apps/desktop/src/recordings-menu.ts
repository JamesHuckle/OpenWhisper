// The menu's recent recordings: one card per saved recording, with its
// transcript or a Transcribe button. main.ts draws the menu first; this looks
// up the cards' place by id, asks the app for the list and draws it.
//
// The list is asked for only while the menu is open (opening the menu always
// asks), and a reply is drawn only if the menu is still open and no newer
// request has started since, so a slow older reply never replaces newer cards.

import { errorMessage } from "./error-message";

type RecordingMetadata = {
  id: string;
  createdAtMs: number;
  name: string;
  source: string;
  mimeType: string;
  fileName: string;
  status: string;
  bytes: number;
  transcript: string;
  error: string;
};

/** What the recording cards need from the page. */
export type RecordingsMenuDeps = {
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  invokeOrToast: (command: string, args: Record<string, unknown>, failureText: string) => void;
  showToast: (message: string) => void;
  log: (message: string) => void;
  isMenuOpen: () => boolean;
  /** True when no dictation or transcription is running. */
  isIdle: () => boolean;
  /** The recording being made or transcribed now, if any. */
  currentRecordingId: () => string | null;
  retranscribe: (recordingId: string) => void;
  /** Lays the window out again after the open menu changed height. */
  relayout: (force: boolean) => Promise<void>;
};

function formatRecordingSize(bytes: number): string {
  const kilobytes = Math.max(1, Math.round(bytes / 1024));
  if (kilobytes < 1024) return `${kilobytes} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function createRecordingsMenu(deps: RecordingsMenuDeps) {
  const { invoke, invokeOrToast, showToast } = deps;
  const recentRecordings = document.getElementById("recent-recordings")!;
  const recordingCardTemplate = document.getElementById("recording-card-template") as HTMLTemplateElement;
  // The newest list request, and the one whose reply the cards show; the cards
  // are current when they are equal.
  let latestRequest = 0;
  let drawnRequest = 0;
  // The request still waiting for its reply, and one idle left to finish that
  // is asked for again should it fail.
  let pendingRequest = 0;
  let retryRequestIfFailed = 0;

  // Asks for the list after a recording was added or changed. With the menu
  // closed it only marks the cards out of date.
  async function refresh() {
    const request = ++latestRequest;
    if (!deps.isMenuOpen()) return;
    pendingRequest = request;
    try {
      const recordings = await invoke<RecordingMetadata[]>("recording_list");
      if (request !== latestRequest || !deps.isMenuOpen()) return;
      drawnRequest = request;
      await drawRecordings(recordings);
    } catch (error) {
      deps.log(`recording list failed=${errorMessage(error)}`);
      if (request === retryRequestIfFailed && request === latestRequest && deps.isIdle()) void refresh();
    } finally {
      if (pendingRequest === request) pendingRequest = 0;
    }
  }

  function disableTranscribeButtons(disabled: boolean) {
    recentRecordings
      .querySelectorAll<HTMLButtonElement>(".recording-transcribe")
      .forEach((button) => (button.disabled = disabled));
  }

  function setTranscriptExpanded(panel: HTMLElement, expanded: boolean) {
    const toggle = panel.querySelector<HTMLButtonElement>(".recording-transcript-toggle")!;
    panel.dataset.expanded = String(expanded);
    toggle.setAttribute("aria-expanded", String(expanded));
    toggle.querySelector(".recording-transcript-toggle-label")!.textContent = expanded ? "Show less" : "Show more";
    toggle.title = expanded ? "Collapse transcript" : "Show full transcript";
  }

  async function drawRecordings(recordings: RecordingMetadata[]) {
    // A recording still listed keeps its card's state: an expanded transcript
    // stays expanded and a focused button keeps focus. It is copied while the
    // cards are built, so a second redraw before the first measures keeps it.
    const previousCards = new Map(
      [...recentRecordings.querySelectorAll<HTMLElement>(".recording-card")].map((card) => [
        card.dataset.recordingId,
        card,
      ]),
    );
    const focused = recentRecordings.contains(document.activeElement) ? document.activeElement! : null;
    const scrollTop = recentRecordings.scrollTop;
    recentRecordings.replaceChildren();
    for (const recording of recordings) {
      const transcript = recording.transcript.trim();
      const card = recordingCardTemplate.content.firstElementChild!.cloneNode(true) as HTMLElement;
      card.dataset.recordingId = recording.id;
      const previousCard = previousCards.get(recording.id);
      const cardPart = <PartElement extends HTMLElement>(selector: string) =>
        card.querySelector<PartElement>(selector)!;
      const when = new Date(recording.createdAtMs).toLocaleString([], {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      });
      cardPart(".recording-row-main").textContent = recording.name;
      cardPart(".recording-row-meta").textContent =
        `${when} | ${formatRecordingSize(recording.bytes)} | ${recording.status}`;
      cardPart(".recording-row").addEventListener("click", () => {
        invokeOrToast("recording_open", { recordingId: recording.id }, "Could not open recording");
      });

      const panel = cardPart(".recording-transcript");
      const transcribeButton = cardPart<HTMLButtonElement>(".recording-transcribe");
      if (transcript) {
        transcribeButton.remove();
        // A single transcript surface serves as both the collapsed preview
        // (CSS line-clamp + fade) and the fully revealed text. Expanding does
        // not render a second copy — the disclosure toggle only unclamps it.
        const transcriptText = cardPart(".recording-transcript-text");
        transcriptText.id = `recording-transcript-${recording.id}`;
        transcriptText.textContent = transcript;

        const copyButton = cardPart(".recording-copy");
        copyButton.setAttribute("aria-label", `Copy transcript for ${recording.name}`);
        copyButton.addEventListener("click", (event) => {
          event.stopPropagation();
          void invoke("copy_to_clipboard", { text: transcript })
            .then(() => showToast("Transcript copied to clipboard"))
            .catch((error) => showToast(errorMessage(error, "Could not copy transcript")));
        });

        const transcriptToggle = cardPart<HTMLButtonElement>(".recording-transcript-toggle");
        transcriptToggle.setAttribute("aria-controls", transcriptText.id);
        transcriptToggle.addEventListener("click", () => {
          setTranscriptExpanded(panel, panel.dataset.expanded !== "true");
          if (deps.isMenuOpen()) void deps.relayout(true);
        });
        const previousPanel = previousCard?.querySelector<HTMLElement>(".recording-transcript");
        if (previousPanel?.dataset.clamped === "true") {
          panel.dataset.clamped = "true";
          transcriptToggle.hidden = false;
          setTranscriptExpanded(panel, previousPanel.dataset.expanded === "true");
        }
      } else {
        panel.remove();
        transcribeButton.title = `Transcribe ${recording.name}`;
        transcribeButton.setAttribute("aria-label", `Transcribe ${recording.name}`);
        transcribeButton.disabled = !deps.isIdle() || recording.id === deps.currentRecordingId();
        transcribeButton.addEventListener("click", () => {
          deps.retranscribe(recording.id);
        });
      }
      recentRecordings.appendChild(card);
      // A focused button that is gone (Transcribe, once transcribed) hands focus to its row.
      if (focused && previousCard?.contains(focused)) {
        (card.querySelector<HTMLElement>(`.${focused.classList[0]}`) ?? cardPart(".recording-row")).focus();
      }
    }
    recentRecordings.scrollTop = scrollTop;
    if (recordings.length === 0) {
      const empty = document.createElement("div");
      empty.className = "recordings-empty";
      empty.textContent = "No saved recordings yet";
      recentRecordings.appendChild(empty);
    }
    // Only offer the disclosure when a preview is actually truncated, so short
    // transcripts read as plain text. Every preview is measured after layout in
    // one frame, then the window gets one layout for the whole redraw.
    await new Promise(requestAnimationFrame);
    const previews = [...recentRecordings.querySelectorAll<HTMLElement>(".recording-transcript")].map(
      (panel) => {
        const text = panel.querySelector(".recording-transcript-text")!;
        // An expanded transcript is unclamped, so it keeps the Show less it had.
        const expanded = panel.dataset.expanded === "true";
        return { panel, clamped: expanded || text.scrollHeight - text.clientHeight > 2 };
      },
    );
    for (const { panel, clamped } of previews) {
      panel.dataset.clamped = String(clamped);
      panel.querySelector<HTMLButtonElement>(".recording-transcript-toggle")!.hidden = !clamped;
    }
    await deps.relayout(true);
  }

  return {
    refresh: () => void refresh(),
    /** The cards were not refreshed while the menu was closed, so a recording
     * transcribed meanwhile can still show Transcribe; the new list redraws them. */
    opened() {
      disableTranscribeButtons(true);
      void refresh();
    },
    /** Transcribe buttons drawn while busy come back on once the cards are
     * current; a list that failed is asked for again, and one still coming
     * is asked for again only if it fails. */
    idle() {
      if (drawnRequest === latestRequest) disableTranscribeButtons(false);
      else if (pendingRequest === latestRequest) retryRequestIfFailed = latestRequest;
      else void refresh();
    },
  };
}
