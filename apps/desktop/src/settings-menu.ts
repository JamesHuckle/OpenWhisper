// The Settings part of the menu: the API key, transcription model, idle pill,
// Hold-to-talk, Dictionary and Refine controls. main.ts draws the menu first;
// this looks up its controls by id, shows the saved settings and saves edits.

import { errorMessage } from "./error-message";
import {
  DEFAULT_TRANSCRIPTION_MODEL,
  transcriptionModelHint,
  type TranscriptionModel,
} from "./models";
import { createSettingsSaver } from "./settings-save";

export type AppSettings = {
  /** How many saves the app made before these settings; a newer answer has a higher one. */
  revision: number;
  hasOpenaiApiKey: boolean;
  openaiApiKeyPreview: string | null;
  transcriptionModel: TranscriptionModel;
  transcriptionPrompt: string;
  /** The spoken language sent with each recording ("en"), or "" to detect it. */
  transcriptionLanguage: string;
  refineEnabled: boolean;
  refinePrompt: string;
  showIdlePill: boolean;
  holdToTalk: boolean;
  /** How long the macOS microphone stays open after a dictation. */
  microphoneReady: MicrophoneReady;
};

export type MicrophoneReady = "off" | "twoMinutes" | "always";

const MICROPHONE_READY_SAVED: Record<MicrophoneReady, string> = {
  off: "Microphone closes after each dictation",
  twoMinutes: "Microphone stays ready for 2 minutes",
  always: "Microphone stays ready",
};

/** What the Settings controls need from the page. */
export type SettingsMenuDeps = {
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  invokeOrToast: (command: string, args: Record<string, unknown>, failureText: string) => void;
  showToast: (message: string) => void;
  isMenuOpen: () => boolean;
  /** Runs each time the menu shows newly loaded or saved settings. */
  settingsShown: () => void;
  /** Lays the window out again after the open menu changed height. */
  relayout: () => void;
};

export function createSettingsMenu(deps: SettingsMenuDeps) {
  const { invoke, showToast } = deps;
  const control = <ControlElement extends HTMLElement>(id: string) =>
    document.getElementById(id) as ControlElement;
  const menuModelSelect = control<HTMLSelectElement>("menu-model-select");
  const menuModelHint = control("menu-model-hint");
  const menuKeyStatus = control("menu-key-status");
  const menuKeyInput = control<HTMLInputElement>("menu-key-input");
  const menuKeyLink = control<HTMLAnchorElement>("menu-key-link");
  const menuPromptInput = control<HTMLTextAreaElement>("menu-prompt-input");
  const menuRefineToggle = control<HTMLInputElement>("menu-refine-toggle");
  const menuRefinePromptInput = control<HTMLTextAreaElement>("menu-refine-prompt-input");
  const menuShowIdlePillToggle = control<HTMLInputElement>("menu-show-idle-pill-toggle");
  const menuHoldToTalkToggle = control<HTMLInputElement>("menu-hold-to-talk-toggle");
  const menuLanguageSelect = control<HTMLSelectElement>("menu-language-select");
  // Only in the macOS app.
  const menuMicrophoneReadySelect = document.getElementById(
    "menu-microphone-ready-select",
  ) as HTMLSelectElement | null;

  // The newest settings the app sent, or placeholders when the first load
  // failed; null until then. Every change passes through applySettingsUi.
  let shownSettings: AppSettings | null = null;
  // The app's settings, so a recording does not ask the app each time; null
  // while the menu shows placeholders.
  const appSettings = () => (shownSettings && shownSettings.revision >= 0 ? shownSettings : null);
  let storedKeyPreview = "";
  let showingStoredKeyPreview = false;
  let keyInputDirty = false;
  let keyRevealInFlight = false;
  let promptDirty = false;
  let refineDirty = false;

  // -------------------------------------------------------------------------
  // API key
  // -------------------------------------------------------------------------
  function applyStoredKeyPreview(preview: string | null) {
    storedKeyPreview = preview ?? "";
    showingStoredKeyPreview = storedKeyPreview.length > 0;
    menuKeyInput.type = showingStoredKeyPreview ? "text" : "password";
    menuKeyInput.value = storedKeyPreview;
  }

  function selectStoredKeyPreview() {
    if (!showingStoredKeyPreview) return;
    requestAnimationFrame(() => menuKeyInput.select());
  }

  function restoreStoredKeyPreview() {
    if (keyInputDirty) return;
    applyStoredKeyPreview(storedKeyPreview || null);
  }

  function syncRefinePromptVisibility() {
    const enabled = menuRefineToggle.checked;
    menuRefinePromptInput.style.display = enabled ? "" : "none";
    menuRefinePromptInput.nextElementSibling?.setAttribute(
      "style",
      enabled ? "" : "display:none",
    );
    if (deps.isMenuOpen()) {
      deps.relayout();
    }
  }

  function syncModelHint() {
    const model = menuModelSelect.value as TranscriptionModel;
    menuModelHint.textContent = transcriptionModelHint(model);
  }

  function applySettingsUi(settings: AppSettings, configuredLabel = "Key configured") {
    // Saves of different settings can answer in any order: an older answer
    // would undo a newer one, here and in the next dictation.
    if (shownSettings && settings.revision < shownSettings.revision) return;
    shownSettings = settings;
    if (!keyInputDirty) applyStoredKeyPreview(settings.openaiApiKeyPreview);
    menuKeyStatus.textContent = settings.hasOpenaiApiKey ? configuredLabel : "Not configured";
    menuKeyStatus.className = `menu-item ${settings.hasOpenaiApiKey ? "key-ok" : "key-missing"}`;
    menuModelSelect.value = settings.transcriptionModel;
    menuLanguageSelect.value = settings.transcriptionLanguage;
    menuShowIdlePillToggle.checked = settings.showIdlePill;
    menuHoldToTalkToggle.checked = settings.holdToTalk;
    if (menuMicrophoneReadySelect) menuMicrophoneReadySelect.value = settings.microphoneReady;
    syncModelHint();
    if (!promptDirty) {
      menuPromptInput.value = settings.transcriptionPrompt;
    }
    if (!refineDirty) {
      menuRefineToggle.checked = settings.refineEnabled;
      menuRefinePromptInput.value = settings.refinePrompt;
      syncRefinePromptVisibility();
    }
    deps.settingsShown();
  }

  const { saveSettings, isSaving } = createSettingsSaver<AppSettings>({
    save: (change) => invoke<AppSettings>("app_save_settings", { change }),
    apply: applySettingsUi,
    showToast,
  });

  async function persistKeyInput() {
    if (!keyInputDirty) return;
    const openaiApiKey = menuKeyInput.value.trim();
    await saveSettings({ openaiApiKey }, {
      busy: "key",
      label: (updated) => (updated.hasOpenaiApiKey ? "Key saved" : "Key cleared"),
      done: (updated) => (updated.hasOpenaiApiKey ? "API key saved" : "API key cleared"),
      // A newer key typed meanwhile stays in the box and is saved on leaving it.
      saved: () => { keyInputDirty = menuKeyInput.value.trim() !== openaiApiKey; },
    });
  }

  async function revealStoredKeyForEdit() {
    if (!showingStoredKeyPreview || keyRevealInFlight) return;

    // The preview stays until the key replaces it, so typing meanwhile replaces it.
    keyRevealInFlight = true;
    requestAnimationFrame(() => menuKeyInput.select());

    try {
      const key = await invoke<string>("app_get_openai_api_key");
      if (keyInputDirty || document.activeElement !== menuKeyInput) {
        return;
      }

      menuKeyInput.value = key;
      showingStoredKeyPreview = false;
      requestAnimationFrame(() => menuKeyInput.select());
    } catch (err) {
      if (!keyInputDirty) {
        restoreStoredKeyPreview();
      }
      showToast(errorMessage(err, "Could not read the API key"));
    } finally {
      keyRevealInFlight = false;
    }
  }

  async function loadSettings() {
    try {
      const settings = await invoke<AppSettings>("app_get_settings");
      applySettingsUi(settings);
    } catch {
      // Shows the last settings the app sent again, undoing a failed change;
      // placeholders (revision -1) only before any arrived, so a recording asks the app again.
      applySettingsUi(shownSettings ?? { revision: -1, hasOpenaiApiKey: false, openaiApiKeyPreview: null, transcriptionModel: DEFAULT_TRANSCRIPTION_MODEL, transcriptionPrompt: "", transcriptionLanguage: "", refineEnabled: true, refinePrompt: "", showIdlePill: true, holdToTalk: true, microphoneReady: "twoMinutes" });
    }
  }

  async function currentSettings(): Promise<AppSettings> {
    // While the model saves, the page keeps an older answer back so it does not
    // undo a newer choice; ask the app, so the recording uses the model it will.
    if (isSaving("model")) return invoke<AppSettings>("app_get_settings");
    return appSettings() ?? invoke<AppSettings>("app_get_settings");
  }

  menuShowIdlePillToggle.addEventListener("change", () =>
    saveSettings({ showIdlePill: menuShowIdlePillToggle.checked }, {
      busy: "showIdlePill",
      done: (updated) => (updated.showIdlePill ? "Idle pill shown" : "Idle pill hidden"),
      onError: loadSettings,
    }),
  );

  menuHoldToTalkToggle.addEventListener("change", () =>
    saveSettings({ holdToTalk: menuHoldToTalkToggle.checked }, {
      busy: "holdToTalk",
      done: (updated) => (updated.holdToTalk ? "Hold to talk enabled" : "Press to start and stop enabled"),
      onError: loadSettings,
    }),
  );

  menuLanguageSelect.addEventListener("change", () =>
    saveSettings({ transcriptionLanguage: menuLanguageSelect.value }, {
      busy: "transcriptionLanguage",
      done: (updated) => (updated.transcriptionLanguage ? "Spoken language: English" : "Spoken language detected automatically"),
      onError: loadSettings,
    }),
  );

  menuMicrophoneReadySelect?.addEventListener("change", () =>
    saveSettings({ microphoneReady: menuMicrophoneReadySelect.value }, {
      busy: "microphoneReady",
      done: (updated) => MICROPHONE_READY_SAVED[updated.microphoneReady],
      onError: loadSettings,
    }),
  );

  menuModelSelect.addEventListener("change", () => {
    syncModelHint();
    return saveSettings({ transcriptionModel: menuModelSelect.value }, {
      busy: "model",
      done: () => "Transcription model saved",
      onError: loadSettings,
    });
  });

  function editStoredKey() {
    selectStoredKeyPreview();
    void revealStoredKeyForEdit();
  }

  menuKeyInput.addEventListener("focus", editStoredKey);
  menuKeyInput.addEventListener("click", editStoredKey);

  // Backspace at the start or Delete at the end still fires beforeinput.
  function deletesNothing(event: InputEvent) {
    const { selectionStart, selectionEnd, value } = menuKeyInput;
    if (!event.inputType?.startsWith("delete") || selectionStart !== selectionEnd) return false;
    if (event.inputType.endsWith("Backward")) return selectionStart === 0;
    return event.inputType.endsWith("Forward") && selectionEnd === value.length;
  }

  menuKeyInput.addEventListener("beforeinput", (event) => {
    if (showingStoredKeyPreview && !deletesNothing(event)) {
      showingStoredKeyPreview = false;
      menuKeyInput.type = "text";
      // Typed text replaces the preview, even with the caret moved off its selection.
      menuKeyInput.value = "";
      keyInputDirty = true;
    }
  });

  menuKeyInput.addEventListener("input", () => {
    if (!showingStoredKeyPreview) {
      keyInputDirty = true;
    }
  });

  menuKeyInput.addEventListener("blur", () => {
    if (!keyInputDirty) {
      restoreStoredKeyPreview();
      return;
    }
    void persistKeyInput();
  });

  menuKeyInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      menuKeyInput.blur();
    }
  });

  menuKeyLink.addEventListener("click", (event) => {
    event.preventDefault();
    deps.invokeOrToast("open_api_keys_page", {}, "Could not open the API keys page");
  });

  // -------------------------------------------------------------------------
  // Transcription prompt (Dictionary)
  // -------------------------------------------------------------------------
  async function persistPromptInput() {
    if (!promptDirty) return;
    const transcriptionPrompt = menuPromptInput.value;
    await saveSettings({ transcriptionPrompt }, {
      busy: "prompt",
      done: () => "Transcription prompt saved",
      // A newer prompt typed meanwhile stays in the box and is saved on leaving it.
      saved: () => { promptDirty = menuPromptInput.value !== transcriptionPrompt; },
      onError: () => { promptDirty = true; },
    });
  }

  menuPromptInput.addEventListener("input", () => {
    promptDirty = true;
  });

  menuPromptInput.addEventListener("blur", () => void persistPromptInput());

  // -------------------------------------------------------------------------
  // Refine
  // -------------------------------------------------------------------------
  async function persistRefineInput() {
    if (!refineDirty) return;
    const refineEnabled = menuRefineToggle.checked;
    const refinePrompt = menuRefinePromptInput.value;
    await saveSettings({ refineEnabled, refinePrompt }, {
      busy: "refine",
      // A newer switch or prompt changed meanwhile stays shown and is saved next.
      saved: () => {
        refineDirty = menuRefineToggle.checked !== refineEnabled || menuRefinePromptInput.value !== refinePrompt;
      },
      onError: () => { refineDirty = true; },
    });
  }

  menuRefineToggle.addEventListener("change", () => {
    refineDirty = true;
    syncRefinePromptVisibility();
    void persistRefineInput();
  });

  menuRefinePromptInput.addEventListener("input", () => {
    refineDirty = true;
  });

  menuRefinePromptInput.addEventListener("blur", () => void persistRefineInput());

  return {
    load: loadSettings,
    current: currentSettings,
    /** The settings the menu shows, null until the first load. */
    shown: () => shownSettings,
    /** True when the settings are loaded and have no OpenAI key. */
    apiKeyKnownMissing: () => appSettings()?.hasOpenaiApiKey === false,
    focusKeyInput: () => menuKeyInput.focus(),
  };
}
