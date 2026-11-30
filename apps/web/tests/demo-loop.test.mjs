import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import "./load-components.mjs";
import { mount } from "./fake-react.mjs";

// A dynamic import, so load-components.mjs is in place first.
const { DemoSection } = await import("../components/demo-section.tsx");

const GMAIL = "Hi Sarah, thanks for your email. I&#x27;ll review the proposal this afternoon and send my feedback by end of day. Looking forward to connecting soon.";
const SLACK = "Hey team, just reviewed the latest PR and everything looks good. Let&#x27;s ship it today — nice work everyone!";
const NEXT_APP_DELAY = 2500;
const TYPING_DELAY = 1200;

const transcript = (html) => html.match(/<div class="text-sm leading-relaxed text-text-muted">(.*?)<\/div>/)[1];
const titleBar = (html) => html.match(/<span class="mr-2">.*?<\/span>([^<]*)<\/div>/)[1];
const shown = (demo) => {
  const html = renderToStaticMarkup(demo.result);
  return [titleBar(html), transcript(html)];
};

/** Move the clock in small steps, so a timer set by another timer starts when that one fired. */
function advance(ms) {
  for (let passed = 0; passed < ms; passed += 5) mock.timers.tick(5);
}

/** Run `check` on a mounted demo whose timers are under the test's control. */
function withDemo(check) {
  mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  const demo = mount(DemoSection);
  try {
    check(demo);
  } finally {
    demo.unmount();
    mock.timers.reset();
  }
}

test("the server's HTML shows the whole Gmail sample and the resting pill", () => {
  const html = renderToStaticMarkup(createElement(DemoSection));
  assert.equal(titleBar(html), "Gmail");
  assert.equal(transcript(html), GMAIL);
  assert.match(html, />OpenWhisper<\/span>/);
});

test("the Gmail sample stays until the loop moves on to type Slack's", () => {
  withDemo((demo) => {
    advance(NEXT_APP_DELAY - 5);
    assert.deepEqual(shown(demo), ["Gmail", GMAIL]);
    advance(5);
    assert.deepEqual(shown(demo), ["Slack", ""]);
    advance(TYPING_DELAY + 15 * 3);
    assert.match(shown(demo)[1], /^Hey<span class="[^"]*animate-pulse/);
    advance(5000);
    assert.equal(shown(demo)[0], "Notion", "Slack finished, and the loop went on");
  });
});

test("the loop comes back round and types the Gmail sample too", () => {
  withDemo((demo) => {
    const order = ["Gmail"];
    let gmailTyped = false;
    for (let ms = 0; ms < 60_000 && !gmailTyped; ms += 15) {
      advance(15);
      const [app, text] = shown(demo);
      if (order.at(-1) !== app) order.push(app);
      gmailTyped = order.length > 1 && app === "Gmail" && text === GMAIL;
    }
    assert.ok(gmailTyped);
    assert.deepEqual(order, ["Gmail", "Slack", "Notion", "Word", "VS Code", "Gmail"]);
  });
});

test("choosing an app before the loop starts types that app's sample, and only that one", () => {
  withDemo((demo) => {
    const buttons = demo.result.props.children.props.children[1].props.children;
    advance(2000);
    buttons[1].props.onClick();
    assert.deepEqual(shown(demo), ["Slack", ""]);
    advance(TYPING_DELAY + 15 * 140);
    assert.deepEqual(shown(demo), ["Slack", SLACK]);
  });
});

test("unmounting stops the loop", () => {
  withDemo((demo) => {
    advance(NEXT_APP_DELAY + TYPING_DELAY + 15);
    demo.unmount();
    const last = demo.result;
    advance(20_000);
    assert.equal(demo.result, last);
  });
});
