// Fails unless every download the site links answers HTTP 200 with a real file (over 1 MB),
// fetched without a GitHub token, as a visitor would. Mac downloads count only while their
// MAC_DOWNLOAD_LIVE switch is on. Run before merging a change that turns a switch on:
//   npm run check-downloads
import * as config from "../lib/config.ts";

const urls = [
  config.WINDOWS_DOWNLOAD_URL,
  config.ANDROID_DOWNLOAD_URL,
  ...(config.MAC_DOWNLOAD_LIVE.openwhisper ? [config.MAC_DOWNLOAD_URL] : []),
  ...(config.MAC_DOWNLOAD_LIVE.openproof ? [config.OPENPROOF_MAC_DOWNLOAD_URL] : []),
];
let failed = false;
for (const url of urls) {
  const response = await fetch(url, { method: "HEAD", redirect: "follow" });
  const bytes = Number(response.headers.get("content-length") ?? 0);
  const ok = response.status === 200 && bytes > 1_000_000;
  failed ||= !ok;
  console.log(`${ok ? "ok  " : "FAIL"} ${response.status} ${(bytes / 1e6).toFixed(1)} MB ${url}`);
}
process.exit(failed ? 1 : 0);
