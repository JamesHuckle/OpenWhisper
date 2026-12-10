export const GITHUB_REPO = "JamesHuckle/OpenWhisper";

export const WINDOWS_DOWNLOAD_URL = `https://github.com/${GITHUB_REPO}/releases/latest/download/OpenWhisper_x64-setup.exe`;

export const ANDROID_DOWNLOAD_URL = `https://github.com/${GITHUB_REPO}/releases/latest/download/OpenWhisper-Android.apk`;

/** Apple silicon only: the Mac builds are arm64. */
export const MAC_DOWNLOAD_URL = `https://github.com/${GITHUB_REPO}/releases/latest/download/OpenWhisper-macOS.dmg`;

export const OPENPROOF_MAC_DOWNLOAD_URL = "https://github.com/JamesHuckle/OpenProof/releases/latest/download/OpenProof-macOS.dmg";

/**
 * Whether each app's Mac download is linked. Turn one on only after its URL answers HTTP 200
 * with a real file (`npm run check-downloads`); until then the site says "Mac coming soon".
 */
export const MAC_DOWNLOAD_LIVE = { openwhisper: false, openproof: false };

export const GITHUB_URL = `https://github.com/${GITHUB_REPO}`;

export const RELEASES_URL = `https://github.com/${GITHUB_REPO}/releases`;
