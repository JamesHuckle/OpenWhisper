import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import "./load-components.mjs";

const config = await import("../lib/config.ts");
const { MARK_VISITOR_PLATFORM_SCRIPT } = await import("../lib/visitor-platform.ts");
const Hero = (await import("../components/hero.tsx")).Hero;
const Nav = (await import("../components/nav.tsx")).Nav;
const OpenProofPage = (await import("../app/openproof/page.tsx")).default;

const render = (component) => renderToStaticMarkup(createElement(component));
const text = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ");
const MAC_URLS = [config.MAC_DOWNLOAD_URL, config.OPENPROOF_MAC_DOWNLOAD_URL];

/** With the Mac downloads switched on or off for one test. */
function withMacLive(live, run) {
  const before = { ...config.MAC_DOWNLOAD_LIVE };
  Object.assign(config.MAC_DOWNLOAD_LIVE, { openwhisper: live, openproof: live });
  try {
    run();
  } finally {
    Object.assign(config.MAC_DOWNLOAD_LIVE, before);
  }
}

/** The download links a visitor sees, as [label, href, filled], on a Mac or not. */
function downloadsSeen(html, onMac) {
  return [...html.matchAll(/<a href="([^"]*)" class="([^"]*)">(.*?)<\/a>/g)]
    .filter(([, , cls]) => {
      const classes = cls.split(/\s+/);
      if (classes.includes("on-mac:hidden")) return !onMac;
      if (classes.includes("on-mac:inline-flex")) return onMac;
      return true;
    })
    .map(([, href, cls, inner]) => [text(inner).trim(), href, cls.split(/\s+/).includes("bg-accent")])
    .filter(([label]) => label.startsWith("Download for"));
}

test("the Mac downloads are fixed-name files of each app's latest GitHub release", () => {
  assert.equal(config.MAC_DOWNLOAD_URL, "https://github.com/JamesHuckle/OpenWhisper/releases/latest/download/OpenWhisper-macOS.dmg");
  assert.equal(config.OPENPROOF_MAC_DOWNLOAD_URL, "https://github.com/JamesHuckle/OpenProof/releases/latest/download/OpenProof-macOS.dmg");
});

test("until a Mac download is live, nothing links it and the pages say Mac is coming soon", () => {
  withMacLive(false, () => {
    const hero = render(Hero);
    const openproof = render(OpenProofPage);
    for (const url of MAC_URLS) assert.ok(!hero.includes(url) && !openproof.includes(url), url);
    assert.deepEqual(downloadsSeen(hero, true), [
      ["Download for Windows", config.WINDOWS_DOWNLOAD_URL, true],
      ["Download for Android", config.ANDROID_DOWNLOAD_URL, false],
    ]);
    assert.match(text(hero), /Mac coming soon/);
    assert.doesNotMatch(hero, /Installing on a Mac/);
    assert.match(text(openproof), /Mac and Windows · coming soon/);
    assert.match(text(openproof), /Download coming soon/);
  });
});

test("once live, Mac visitors get the Mac download first and filled in; everyone else gets Windows first", () => {
  withMacLive(true, () => {
    const hero = render(Hero);
    assert.deepEqual(downloadsSeen(hero, false), [
      ["Download for Windows", config.WINDOWS_DOWNLOAD_URL, true],
      ["Download for Mac", config.MAC_DOWNLOAD_URL, false],
      ["Download for Android", config.ANDROID_DOWNLOAD_URL, false],
    ]);
    assert.deepEqual(downloadsSeen(hero, true), [
      ["Download for Mac", config.MAC_DOWNLOAD_URL, true],
      ["Download for Windows", config.WINDOWS_DOWNLOAD_URL, false],
      ["Download for Android", config.ANDROID_DOWNLOAD_URL, false],
    ]);
    const nav = render(Nav);
    assert.deepEqual(downloadsSeen(nav, false), [["Download for Windows", config.WINDOWS_DOWNLOAD_URL, true]]);
    assert.deepEqual(downloadsSeen(nav, true), [["Download for Mac", config.MAC_DOWNLOAD_URL, true]]);
    assert.match(text(hero), /Mac with Apple silicon/);
    assert.match(text(hero), /This Mac has an Intel chip\. OpenWhisper for Mac needs Apple silicon/);
  });
});

test("the Mac install steps say the app is not notarised and walk through Open Anyway and the permissions", () => {
  withMacLive(true, () => {
    for (const [html, permissions] of [
      [render(Hero), /allow the microphone and Accessibility/],
      [render(OpenProofPage), /allow Accessibility/],
    ]) {
      const steps = text(html.slice(html.indexOf("<details")));
      assert.match(steps, /Installing on a Mac/);
      assert.match(steps, /Apple has not notarised it/);
      assert.match(steps, /open System Settings &gt; Privacy &amp; Security, click Open Anyway, then Open\. You do this once\./);
      assert.match(steps, permissions);
      assert.doesNotMatch(text(html), /no warning|is notarised|notarized/i);
    }
  });
});

test("once live, the OpenProof page offers its Mac download for Apple silicon", () => {
  withMacLive(true, () => {
    const html = render(OpenProofPage);
    assert.deepEqual(downloadsSeen(html, true), [["Download for Mac", config.OPENPROOF_MAC_DOWNLOAD_URL, true]]);
    assert.match(text(html), /Mac · Windows coming soon/);
    assert.match(text(html), /macOS 13 or later, on a Mac with Apple silicon/);
    assert.doesNotMatch(text(html), /Download coming soon/);
  });
});

test("the head script marks Macs, and Intel Macs when the browser says the chip, but not iPads or PCs", async () => {
  const run = async (userAgent, { maxTouchPoints = 0, architecture } = {}) => {
    const dataset = {};
    const navigator = { userAgent, maxTouchPoints };
    if (architecture) navigator.userAgentData = { getHighEntropyValues: async () => ({ architecture }) };
    new Function("navigator", "document", MARK_VISITOR_PLATFORM_SCRIPT)(navigator, { documentElement: { dataset } });
    await new Promise((resolve) => setImmediate(resolve));
    return dataset;
  };
  const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
  assert.deepEqual(await run(MAC), { os: "mac" });
  assert.deepEqual(await run(MAC, { architecture: "arm" }), { os: "mac" });
  assert.deepEqual(await run(MAC, { architecture: "x86" }), { os: "mac", chip: "intel" });
  assert.deepEqual(await run(MAC, { maxTouchPoints: 5 }), {}, "an iPad");
  const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
  assert.deepEqual(await run(IPHONE), {}, "an iPhone, even without touch points");
  assert.deepEqual(await run("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0"), {});
  assert.deepEqual(await run("Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/131.0"), {});
});
