import { DividerGlow } from "./divider-glow";
import { DownloadRow } from "./download-row";

export function CTASection() {
  return (
    <section className="relative px-6 py-32">
      <DividerGlow />

      <div className="mx-auto max-w-2xl text-center">
        <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
          Stop typing. Start talking.
        </h2>
        <p className="mt-4 text-lg text-text-muted">
          Download OpenWhisper and turn your voice into text in any app,
          instantly.
        </p>

        <DownloadRow githubLabel="Star on GitHub" />
      </div>
    </section>
  );
}
