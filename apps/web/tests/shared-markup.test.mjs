import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import "./load-components.mjs";
import { mount } from "./fake-react.mjs";
import { fakeViewport } from "./fake-viewport.mjs";

// Dynamic imports, so load-components.mjs is in place first.
const config = await import("../lib/config.ts");
const load = async (path, name) => (await import(`../${path}`))[name];
const Hero = await load("components/hero.tsx", "Hero");
const CTASection = await load("components/cta-section.tsx", "CTASection");
const FloatingMic = await load("components/floating-mic.tsx", "FloatingMic");
const DemoSection = await load("components/demo-section.tsx", "DemoSection");
const HowItWorks = await load("components/how-it-works.tsx", "HowItWorks");
const Features = await load("components/features.tsx", "Features");
const Family = await load("components/family.tsx", "Family");
const icons = await import("../components/icons.tsx");
const { metadata } = await import("../app/layout.tsx");
const AppIcon = await load("components/app-icon.tsx", "AppIcon");
const OpenProofPage = await load("app/openproof/page.tsx", "default");
const ZoonMeetingsPage = await load("app/zoon-meetings/page.tsx", "default");

/** Class names in one order, so a class list is compared by its classes only. */
const normalize = (html) =>
  html.replace(/class="([^"]*)"/g, (_, names) => `class="${names.trim().split(/\s+/).sort().join(" ")}"`);
const render = (component) => normalize(renderToStaticMarkup(createElement(component)));
const markupOf = (mounted) => normalize(renderToStaticMarkup(mounted.result));

/** The tags and text between the first `start` and the next `end`. */
function between(html, start, end) {
  const from = html.indexOf(start);
  assert.notEqual(from, -1, `${start} is rendered`);
  const to = html.indexOf(end, from + start.length);
  assert.notEqual(to, -1, `${end} follows ${start}`);
  return html.slice(from + start.length, to);
}
const occurrences = (html, text) => html.split(text).length - 1;

const DOWNLOAD_ROW = normalize('class="mt-10 flex flex-col items-center gap-4 sm:flex-row sm:flex-wrap sm:justify-center"');
const HERO_DOWNLOAD_ROW = normalize(
  'class="animate-fade-in-up delay-500 mt-10 flex flex-col items-center gap-4 sm:flex-row sm:flex-wrap sm:justify-center"',
);
const GITHUB_LINK = normalize(
  'class="inline-flex items-center gap-2 rounded-xl border border-border px-6 py-4 text-sm font-medium text-text-muted transition-colors hover:border-text-muted hover:text-text"',
);

const WINDOWS = [config.WINDOWS_DOWNLOAD_URL, "Download for Windows"];
const MAC = [config.MAC_DOWNLOAD_URL, "Download for Mac"];

for (const [name, component, row, label, otherLabel] of [
  ["hero", Hero, HERO_DOWNLOAD_ROW, "View on GitHub", "Star on GitHub"],
  ["bottom section", CTASection, DOWNLOAD_ROW, "Star on GitHub", "View on GitHub"],
]) {
  test(`the ${name}'s download row offers Windows, Mac (once live), Android and "${label}"`, () => {
    const html = render(component);
    assert.equal(occurrences(html, `<div ${row}>`), 1);
    const inRow = between(html, `<div ${row}>`, "</div>");
    const links = inRow.match(/<a [^>]*>.*?<\/a>/g);
    assert.equal(links.join(""), inRow, "only links in the row");
    assert.deepEqual(
      links.map((a) => [a.match(/href="([^"]*)"/)[1], a.replace(/<[^>]*>/g, "").trim()]),
      [
        // Mac visitors see the second Windows and Mac pair, the others the first (mac-download.test.mjs).
        ...(config.MAC_DOWNLOAD_LIVE.openwhisper ? [WINDOWS, MAC, WINDOWS, MAC] : [WINDOWS]),
        [config.ANDROID_DOWNLOAD_URL, "Download for Android"],
        [config.GITHUB_URL, label],
      ],
    );
    const github = links.at(-1);
    assert.match(github, /target="_blank" rel="noopener noreferrer"/);
    assert.ok(github.includes(GITHUB_LINK));
    assert.match(github, /<svg class="h-5 w-5"/);
    assert.doesNotMatch(html, new RegExp(otherLabel));
  });
}

/** The seven placeholder bars, `width` px wide and as far apart. */
const bars = (width) =>
  normalize(
    `<div class="flex items-center gap-[${width}px]">` +
      [4, 8, 11, 7, 10, 5, 8]
        .map((h, i) => {
          const bar = createElement("div", { style: { height: `${h}px`, animationDelay: `${i * 0.09}s` } });
          return renderToStaticMarkup(bar).replace("<div", `<div class="w-[${width}px] rounded-full bg-black/70 animate-wave-bar"`);
        })
        .join("") +
      "</div>",
  );
const visualizer = (sizeClasses) => normalize(`<div class="relative ${sizeClasses}">`);
const HERO_WAVE_BOX = normalize('<div class="ml-2 flex h-5 items-center">');
const DEMO_LIVE_BOX = normalize('<div class="flex h-4 items-center">');

function grantMicrophone() {
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { mediaDevices: { getUserMedia: async () => ({ getTracks: () => [] }) } },
  });
}

/** The first rendered element that `matches`. */
function find(node, matches) {
  if (Array.isArray(node)) return node.map((child) => find(child, matches)).find(Boolean);
  if (!node?.props) return undefined;
  return matches(node) ? node : find(node.props.children, matches);
}
const pillOf = (mounted) => find(mounted.result, (node) => node.props.role === "button");
const firstAppButton = (mounted) => find(mounted.result, (node) => node.type === "button");

test("the hero pill animates 3 px bars when active, and shows the live wave while the mic is on", async () => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  grantMicrophone();
  const mic = mount(FloatingMic);
  try {
    assert.doesNotMatch(markupOf(mic), /animate-wave-bar|<canvas/, "idle: the icon alone");
    mock.timers.tick(800);
    assert.ok(markupOf(mic).includes(`${HERO_WAVE_BOX}${bars(3)}</div>`));

    mic.result.props.onMouseEnter();
    assert.doesNotMatch(markupOf(mic), /animate-wave-bar|<canvas/, "hovered: the dots and arrow instead");

    await pillOf(mic).props.onClick();
    const live = markupOf(mic);
    assert.ok(live.includes(`${HERO_WAVE_BOX}${visualizer("h-7 w-12")}`));
    assert.match(live, /<canvas width="48" height="28"/);
    assert.doesNotMatch(live, /animate-wave-bar/);
  } finally {
    mic.unmount();
    mock.timers.reset();
  }
});

test("the demo pill animates 2 px bars while it types, and shows the live wave while the mic is on", async () => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  grantMicrophone();
  const viewport = fakeViewport();
  const demo = mount(DemoSection);
  viewport.scroll(true);
  const pill = () => normalize(renderToStaticMarkup(pillOf(demo)));
  try {
    assert.match(pill(), /<\/svg><span class="[^"]*">OpenWhisper<\/span><\/div>$/);
    firstAppButton(demo).props.onClick();
    mock.timers.tick(1200);
    assert.ok(pill().endsWith(`</svg>${bars(2)}</div>`));

    await pillOf(demo).props.onClick();
    const live = pill();
    assert.ok(live.includes(`</svg>${DEMO_LIVE_BOX}${visualizer("h-6 w-12")}`));
    assert.match(live, /<canvas width="48" height="24"/);
    assert.doesNotMatch(live, /animate-wave-bar/);
  } finally {
    demo.unmount();
    viewport.restore();
    mock.timers.reset();
  }
});

for (const [page, id, title, subtitle] of [
  [OpenProofPage, "openproof", "OpenProof", /^(Mac and Windows · coming soon|Mac · Windows coming soon)$/],
  [ZoonMeetingsPage, "zoon-meetings", "Zoon Meetings for Android", /^Version \S+ · Android 13 or later$/],
]) {
  test(`the ${title} page has the top bar, its icon, heading and subtitle, its text and the footer`, () => {
    const html = render(page);
    assert.match(html, /^<nav /);
    assert.ok(between(html, "<nav ", "</nav>").includes(`href="/${id}"`));
    const main = between(html, normalize('</nav><main class="px-6 pb-24 pt-32"><div class="mx-auto max-w-2xl">'), "</div></main><footer");
    const header = between(main, '<div class="flex gap-4 items-center">', "</div></div>");
    assert.ok(main.startsWith('<div class="flex gap-4 items-center"><svg'));
    assert.equal(header.match(/<svg .*<\/svg>/)[0], normalize(renderToStaticMarkup(createElement(AppIcon, { id, className: "h-14 w-14 shrink-0" }))));
    const [, shownTitle, shownSubtitle] = header.match(
      /<\/svg><div><h1 class="font-bold sm:text-4xl text-3xl tracking-tight">([^<]*)<\/h1><p class="mt-1 text-text-muted">([^<]*)<\/p>$/,
    );
    assert.equal(shownTitle, title);
    assert.match(shownSubtitle, subtitle);
    assert.ok(main.includes('</div></div><p class="leading-relaxed mt-8 text-lg text-text-muted">'), "its text follows the header");
    assert.match(html, /<\/footer>$/);
  });
}

for (const [name, strokeWidth, shapes] of [
  ["MicIcon", 1.5, '<path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"></path><path d="M19 10v2a7 7 0 0 1-14 0v-2"></path><line x1="12" x2="12" y1="19" y2="22"></line>'],
  ["DownloadIcon", 2, '<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path><polyline points="7 10 12 15 17 10"></polyline><line x1="12" x2="12" y1="15" y2="3"></line>'],
  ["AndroidIcon", 1.7, '<path d="m8 6-2-3M16 6l2-3"></path><path d="M5 10h14v7a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-7Z"></path><path d="M7 10V9a5 5 0 0 1 10 0v1M8.5 7.5h.01M15.5 7.5h.01M8 19v2M16 19v2M3 11v5M21 11v5"></path>'],
  ["KeyboardIcon", 1.5, '<rect x="2" y="4" width="20" height="16" rx="2"></rect><path d="M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10"></path>'],
  ["ZapIcon", 2, '<polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2"></polygon>'],
  ["GlobeIcon", 1.5, '<circle cx="12" cy="12" r="10"></circle><path d="M2 12h20M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"></path>'],
  ["LockIcon", 1.5, '<rect width="18" height="11" x="3" y="11" rx="2" ry="2"></rect><path d="M7 11V7a5 5 0 0 1 10 0v4"></path>'],
]) {
  test(`${name} draws its shapes in ${strokeWidth} px strokes of the text colour`, () => {
    const svg = (className) =>
      `<svg class="${className}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${strokeWidth}" stroke-linecap="round" stroke-linejoin="round">${shapes}</svg>`;
    assert.equal(renderToStaticMarkup(createElement(icons[name], { className: "h-5 w-5" })), svg("h-5 w-5"));
    assert.equal(renderToStaticMarkup(createElement(icons[name])), svg(""));
  });
}

const sectionHeading = (wrapper, paragraph, title, text) =>
  normalize(
    `<div class="${wrapper}"><h2 class="text-3xl font-bold tracking-tight sm:text-4xl">${title}</h2><p class="${paragraph}">${text}</p></div>`,
  );
const DIVIDER_GLOW = normalize(
  '<div class="pointer-events-none absolute inset-x-0 top-0 h-px bg-gradient-to-r from-transparent via-accent/30 to-transparent"></div>',
);
const CENTERED = ["mb-16 text-center", "mt-4 text-lg text-text-muted"];

for (const [name, component, glows, heading] of [
  ["demo", DemoSection, 0, [...CENTERED, "See it in action", "Works with every app on your desktop. No plugins, no extensions."]],
  ["how it works", HowItWorks, 0, [...CENTERED, "Three seconds to start", "No setup, no learning curve. It just works."]],
  ["features", Features, 1, [...CENTERED, "Built for speed and simplicity", "No bloat, no complexity. Just voice-to-text that works."]],
  ["family", Family, 1, ["mb-14 text-center", "mx-auto mt-4 max-w-xl text-lg text-text-muted", "Speak it · Record it · Proofread it", "Three small apps that work together."]],
]) {
  test(`the ${name} section opens with its heading${glows ? ", under a divider glow" : ""}`, () => {
    const html = render(component);
    const opening = `<div class="max-w-5xl mx-auto">${sectionHeading(...heading)}`;
    assert.match(html, /^<section [^>]*>/);
    assert.ok(html.replace(/^<section [^>]*>/, "").startsWith((glows ? DIVIDER_GLOW : "") + opening));
    assert.equal(occurrences(html, DIVIDER_GLOW), glows);
  });
}

test("the bottom section opens with the divider glow", () => {
  const html = render(CTASection);
  assert.ok(html.replace(/^<section [^>]*>/, "").startsWith(DIVIDER_GLOW));
  assert.equal(occurrences(html, DIVIDER_GLOW), 1);
});

test("the page title and the social previews share one title, and the previews a short description", () => {
  const title = "OpenWhisper — Voice to text, everywhere";
  const description = "A tiny floating microphone that transcribes your speech in real-time and pastes it into any app.";
  assert.equal(metadata.title, title);
  assert.deepEqual(metadata.openGraph, { title, description, type: "website" });
  assert.deepEqual(metadata.twitter, { title, description, card: "summary_large_image" });
});

test("the search description gives the shortcut the Windows app listens for", () => {
  assert.match(metadata.description, /Hold Ctrl\+Space to record, release to finish\./);
  assert.doesNotMatch(metadata.description, /Win\+S|Enter/);
});
