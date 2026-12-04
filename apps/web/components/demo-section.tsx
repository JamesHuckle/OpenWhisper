"use client";

import { useState, useEffect, useRef, type RefObject } from "react";
import { MicIcon } from "./icons";
import { PillWave } from "./pill-wave";
import { SectionHeading } from "./section-heading";
import { useMicStream } from "./use-mic-stream";

const DEMO_APPS = [
  {
    name: "Gmail",
    icon: "📧",
    text: "Hi Sarah, thanks for your email. I'll review the proposal this afternoon and send my feedback by end of day. Looking forward to connecting soon.",
  },
  {
    name: "Slack",
    icon: "💬",
    text: "Hey team, just reviewed the latest PR and everything looks good. Let's ship it today — nice work everyone!",
  },
  {
    name: "Notion",
    icon: "📝",
    text: "Meeting notes: we agreed to push the release to next Friday and focus on bug fixes and polish this week. Alex to lead the QA pass.",
  },
  {
    name: "Word",
    icon: "📄",
    text: "The Q3 review shows a 23% increase in customer satisfaction scores compared to last year, driven by improved support response times.",
  },
  {
    name: "VS Code",
    icon: "🧑‍💻",
    text: "TODO: refactor the auth middleware to use JWT tokens instead of session-based auth for better scalability across services.",
  },
];

type Phase = "idle" | "recording" | "done";

/** Whether the visitor can see any of the element: it is in the viewport, and the tab is showing. */
function useCanBeSeen(element: RefObject<HTMLElement | null>) {
  const [canBeSeen, setCanBeSeen] = useState(false);

  useEffect(() => {
    let inViewport = false;
    const update = () => setCanBeSeen(inViewport && document.visibilityState === "visible");
    const observer = new IntersectionObserver((entries) => {
      inViewport = entries[entries.length - 1].isIntersecting;
      update();
    });
    observer.observe(element.current!);
    document.addEventListener("visibilitychange", update);
    return () => {
      observer.disconnect();
      document.removeEventListener("visibilitychange", update);
    };
  }, [element]);

  return canBeSeen;
}

export function DemoSection() {
  const [activeApp, setActiveApp] = useState(0);
  // The first sample is there in full from the server's HTML, and the loop below goes on from it.
  const [phase, setPhase] = useState<Phase>("done");
  const [typedLength, setTypedLength] = useState(DEMO_APPS[0].text.length);
  const [audioStream, handleMicClick] = useMicStream();
  const demoWindow = useRef<HTMLDivElement>(null);
  const canBeSeen = useCanBeSeen(demoWindow);
  const { text } = DEMO_APPS[activeApp];
  const allTyped = typedLength >= text.length;

  const runDemo = (appIndex: number) => {
    setActiveApp(appIndex);
    setPhase("idle");
    setTypedLength(0);
  };

  // Each phase leads to the next, and the last one to the next app. Out of sight
  // no timer runs, and the demo goes on from the same character when seen again.
  useEffect(() => {
    if (!canBeSeen) return;
    if (phase === "recording" && !allTyped) {
      const typing = setInterval(() => setTypedLength((length) => length + 1), 15);
      return () => clearInterval(typing);
    }
    const next =
      phase === "idle" ? setTimeout(() => setPhase("recording"), 1200)
      : phase === "recording" ? setTimeout(() => setPhase("done"), 300)
      : setTimeout(() => runDemo((activeApp + 1) % DEMO_APPS.length), 2500);
    return () => clearTimeout(next);
  }, [canBeSeen, phase, allTyped, activeApp]);

  return (
    <section id="demo" className="relative px-6 py-32">
      <div className="mx-auto max-w-5xl">
        <SectionHeading
          title="See it in action"
          text="Works with every app on your desktop. No plugins, no extensions."
        />

        {/* App selector */}
        <div className="mb-8 flex flex-wrap items-center justify-center gap-3">
          {DEMO_APPS.map((app, i) => (
            <button
              key={app.name}
              onClick={() => runDemo(i)}
              className={`flex cursor-pointer items-center gap-2 rounded-full border px-4 py-2 text-sm transition-all ${
                i === activeApp
                  ? "border-accent/50 bg-accent/10 text-text"
                  : "border-border bg-bg-elevated text-text-muted hover:border-accent/30 hover:text-text"
              }`}
            >
              <span>{app.icon}</span>
              {app.name}
            </button>
          ))}
        </div>

        {/* Demo window */}
        <div ref={demoWindow} className="relative mx-auto max-w-2xl">
          <div className="overflow-hidden rounded-2xl border border-border bg-bg-elevated shadow-2xl shadow-black/40">
            {/* Title bar */}
            <div className="flex items-center gap-2 border-b border-border px-4 py-3">
              <div className="flex gap-1.5">
                <div className="h-3 w-3 rounded-full bg-red-500/70" />
                <div className="h-3 w-3 rounded-full bg-yellow-500/70" />
                <div className="h-3 w-3 rounded-full bg-green-500/70" />
              </div>
              <div className="flex-1 text-center text-sm text-text-muted">
                <span className="mr-2">{DEMO_APPS[activeApp].icon}</span>
                {DEMO_APPS[activeApp].name}
              </div>
            </div>

            {/* Content area */}
            <div className="relative min-h-[160px] p-6">
              <div className="text-sm leading-relaxed text-text-muted">
                {text.slice(0, typedLength)}
                {phase === "recording" && (
                  <span className="ml-0.5 inline-block h-4 w-0.5 animate-pulse bg-accent" />
                )}
              </div>

            </div>
          </div>

          {/* Floating pill overlay — matches actual app */}
          <div className="absolute left-1/2 -bottom-5 -translate-x-1/2 flex items-center gap-2.5">
            <div
              role="button"
              tabIndex={0}
              onClick={handleMicClick}
              onKeyDown={(e) => e.key === "Enter" && handleMicClick()}
              className={`
                flex cursor-pointer items-center gap-2 rounded-full px-3 py-2
                shadow-xl transition-all duration-500
                ${
                  phase === "recording" || audioStream
                    ? "bg-accent shadow-accent/30 scale-105"
                    : "border border-border bg-bg-elevated shadow-black/30"
                }
              `}
            >
              <MicIcon
                className={`h-3.5 w-3.5 flex-shrink-0 transition-colors ${
                  phase === "recording" || audioStream ? "text-black" : "text-text-muted"
                }`}
              />
              {phase === "recording" || audioStream ? (
                <PillWave
                  stream={audioStream}
                  barWidth={2}
                  height={24}
                  className="h-6 w-12"
                  liveWrapperClassName="flex h-4 items-center"
                />
              ) : (
                <span className="text-[11px] font-medium text-text-muted">
                  OpenWhisper
                </span>
              )}
            </div>
            <span className="whitespace-nowrap text-xs text-text-muted">
              Hold{" "}
              <kbd className="rounded border border-border bg-bg-subtle px-1 py-0.5 font-mono text-[11px] text-text">
                Ctrl+Space
              </kbd>{" "}
              to speak
            </span>
          </div>
        </div>
      </div>
    </section>
  );
}
