import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import "./load-components.mjs";
import { mount } from "./fake-react.mjs";

// Dynamic imports, so load-components.mjs is in place first.
const config = await import("../lib/config.ts");
const load = async (path, name) => (await import(`../${path}`))[name];
const Hero = await load("components/hero.tsx", "Hero");
const CTASection = await load("components/cta-section.tsx", "CTASection");
const FloatingMic = await load("components/floating-mic.tsx", "FloatingMic");
const DemoSection = await load("components/demo-section.tsx", "DemoSection");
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

for (const [name, component, row, label, otherLabel] of [
  ["hero", Hero, HERO_DOWNLOAD_ROW, "View on GitHub", "Star on GitHub"],
  ["bottom section", CTASection, DOWNLOAD_ROW, "Star on GitHub", "View on GitHub"],
]) {
  test(`the ${name}'s download row offers Windows, Android and "${label}"`, () => {
    const html = render(component);
    assert.equal(occurrences(html, `<div ${row}>`), 1);
    const inRow = between(html, `<div ${row}>`, "</div>");
    const links = inRow.match(/<a [^>]*>.*?<\/a>/g);
    assert.equal(links.join(""), inRow, "only links in the row");
    assert.deepEqual(
      links.map((a) => [a.match(/href="([^"]*)"/)[1], a.replace(/<[^>]*>/g, "").trim()]),
      [
        [config.WINDOWS_DOWNLOAD_URL, "Download for Windows"],
        [config.ANDROID_DOWNLOAD_URL, "Download for Android"],
        [config.GITHUB_URL, label],
      ],
    );
    assert.match(links[2], /target="_blank" rel="noopener noreferrer"/);
    assert.ok(links[2].includes(GITHUB_LINK));
    assert.match(links[2], /<svg class="h-5 w-5"/);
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
  const demo = mount(DemoSection);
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
    mock.timers.reset();
  }
});

for (const [page, id, title, subtitle] of [
  [OpenProofPage, "openproof", "OpenProof", /^Windows · coming soon$/],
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
