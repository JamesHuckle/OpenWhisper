// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeAll, expect, it } from "vitest";

// Applies the real stylesheet and checks which of the pill's parts each state
// shows, and that the pointer reaches exactly the controls it shows.
beforeAll(() => {
  const style = document.createElement("style");
  style.textContent = readFileSync(resolve(import.meta.dirname, "styles.css"), "utf8");
  document.head.append(style);
  document.body.innerHTML = `
    <div id="widget">
      <span class="meter"><svg class="meter-idle-wave"></svg><canvas class="meter-canvas"></canvas></span>
      <button class="stop-btn"></button>
      <button class="mic-btn"></button>
      <span class="record-control"><svg class="icon-spin"></svg></span>
      <button class="dropdown-btn"></button>
    </div>
    <span class="menu-section"></span>
    <span class="menu-section menu-section-inline"></span>`;
});

const controls = ["stop-btn", "mic-btn", "record-control", "dropdown-btn"];
const parts = ["meter", "meter-idle-wave", "meter-canvas", "icon-spin", ...controls];
const idleParts = ["meter", "mic-btn", "record-control", "dropdown-btn"];
const busyControls = ["stop-btn", "record-control", "dropdown-btn"];

it.each([
  ["collapsed", { state: "idle", expanded: "false" }, [] as string[]],
  ["idle", { state: "idle" }, idleParts],
  ["idle and hovered", { state: "idle", hovered: "true" }, idleParts],
  ["idle with the menu open", { state: "idle", menuOpen: "true" }, idleParts],
  ["recording silence", { state: "recording", silent: "true" }, ["meter", "meter-idle-wave", "meter-canvas", ...busyControls]],
  ["recording sound", { state: "recording", silent: "false" }, ["meter", "meter-canvas", ...busyControls]],
  ["transcribing", { state: "transcribing" }, ["meter", "meter-idle-wave", "icon-spin", ...busyControls]],
  ["showing a notice", { state: "idle", notice: "true" }, ["dropdown-btn"]],
])("shows the right parts of the pill when %s", (_name, attributes, shown) => {
  const widget = document.getElementById("widget")!;
  for (const key of Object.keys(widget.dataset)) delete widget.dataset[key];
  Object.assign(widget.dataset, { expanded: "true", ...attributes });
  const styleOf = (part: string) => getComputedStyle(document.querySelector(`.${part}`)!);

  expect(parts.filter((part) => styleOf(part).display !== "none" && styleOf(part).opacity !== "0")).toEqual(shown);
  expect(controls.filter((part) => styleOf(part).pointerEvents !== "none")).toEqual(
    controls.filter((part) => shown.includes(part)),
  );
});

it("draws a toggle row's label like a menu section heading without its padding", () => {
  const [heading, label] = Array.from(document.querySelectorAll(".menu-section"), (element) => getComputedStyle(element));
  for (const name of ["font-size", "font-weight", "letter-spacing", "text-transform", "color"]) {
    expect(label.getPropertyValue(name)).toBe(heading.getPropertyValue(name));
  }
  expect([heading.padding, label.padding]).toEqual(["8px 16px 6px", "0px"]);
});
