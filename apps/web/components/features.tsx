import { DividerGlow } from "./divider-glow";
import { ZapIcon, GlobeIcon, LockIcon, MicIcon } from "./icons";
import { SectionHeading } from "./section-heading";

const FEATURES = [
  {
    icon: ZapIcon,
    title: "Blazing fast",
    description:
      "Powered by OpenAI's latest speech models. Transcription starts before you finish speaking.",
  },
  {
    icon: GlobeIcon,
    title: "Works everywhere",
    description:
      "Slack, VS Code, Gmail, Word, Notion — if you can type in it, OpenWhisper works with it.",
  },
  {
    icon: MicIcon,
    title: "Always-on-top mic",
    description:
      "A sleek floating pill that hovers above every window. Stays out of your way but always within reach.",
  },
  {
    icon: LockIcon,
    title: "Just your OpenAI key",
    description:
      "Paste in your OpenAI API key and you're done. Audio goes straight to OpenAI — nothing stored, nothing logged.",
  },
];

export function Features() {
  return (
    <section id="features" className="relative px-6 py-32">
      <DividerGlow />

      <div className="mx-auto max-w-5xl">
        <SectionHeading
          title="Built for speed and simplicity"
          text="No bloat, no complexity. Just voice-to-text that works."
        />

        <div className="grid gap-6 sm:grid-cols-2">
          {FEATURES.map((feature) => (
            <div
              key={feature.title}
              className="group rounded-2xl border border-border bg-bg-elevated/30 p-8 transition-all hover:border-accent/20 hover:bg-bg-elevated/60"
            >
              <div className="mb-4 flex h-11 w-11 items-center justify-center rounded-xl bg-accent/10 transition-colors group-hover:bg-accent/20">
                <feature.icon className="h-5 w-5 text-accent" />
              </div>
              <h3 className="mb-2 text-lg font-semibold">{feature.title}</h3>
              <p className="text-sm leading-relaxed text-text-muted">
                {feature.description}
              </p>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}
