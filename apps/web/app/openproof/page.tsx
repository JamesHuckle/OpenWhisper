import type { Metadata } from "next";
import { AppPage } from "@/components/app-page";
import { DownloadButton } from "@/components/download-button";
import { MacInstallSteps } from "@/components/mac-install-steps";
import { MAC_DOWNLOAD_LIVE, OPENPROOF_MAC_DOWNLOAD_URL } from "@/lib/config";

// OpenProof (JamesHuckle/OpenProof): the Mac app is downloaded from its GitHub releases once
// MAC_DOWNLOAD_LIVE.openproof is on; the Windows app is not packaged for download yet.
export const metadata: Metadata = {
  title: "OpenProof: spelling and grammar in every app",
  description: "Underlines spelling and grammar mistakes as you write, in any app on Mac or Windows. Never rewrites your wording.",
};

const POINTS = [
  {
    title: "Mistakes only",
    body: "Spelling, grammar, punctuation and capitals. Your wording is left alone: no suggestions to sound clearer, shorter or more formal.",
  },
  {
    title: "In every app",
    body: "Gmail, Slack, WhatsApp, Word, Teams and the rest. Mistakes are underlined in place; right-click one to see the fix, then accept or ignore it.",
  },
  {
    title: "Never in the way",
    body: "Each sentence is checked as you finish it, in the background. A small badge on the text box shows the count; Ctrl+Alt+Q (Ctrl+Option+Q on a Mac) lists every fix and Enter accepts them all.",
  },
  {
    title: "Made for OpenWhisper",
    body: "Dictate with OpenWhisper, then OpenProof tidies the result. Right-click the badge to have the whole message rephrased when you want it.",
  },
];

export default function OpenProofPage() {
  return (
    <AppPage
      id="openproof"
      title="OpenProof"
      subtitle={MAC_DOWNLOAD_LIVE.openproof ? "Mac · Windows coming soon" : "Mac and Windows · coming soon"}
    >
      <p className="mt-8 text-lg leading-relaxed text-text-muted">
        Spelling and grammar checked as you write, in every app you write in. Like Grammarly, but it only fixes{" "}
        <span className="text-text">mistakes</span>, never the way you put things.
      </p>

      {MAC_DOWNLOAD_LIVE.openproof ? (
        <div className="mt-8 flex flex-col items-start">
          <DownloadButton platform="mac" href={OPENPROOF_MAC_DOWNLOAD_URL} main />
          <p className="mt-3 text-sm text-text-muted">macOS 13 or later, on a Mac with Apple silicon (M1 or later).</p>
          <MacInstallSteps
            app="OpenProof"
            permissions="When OpenProof asks, allow Accessibility, so it can read and fix what you write. It lives in the menu bar."
          />
        </div>
      ) : (
        <div className="mt-8 inline-flex items-center gap-2 rounded-xl border border-border px-5 py-3 text-text-muted">
          <span className="h-2 w-2 rounded-full bg-[#7aa2ff]" />
          Download coming soon
        </div>
      )}

      <ul className="mt-14 grid gap-8 sm:grid-cols-2">
        {POINTS.map((p) => (
          <li key={p.title}>
            <h2 className="font-semibold">{p.title}</h2>
            <p className="mt-1 leading-relaxed text-text-muted">{p.body}</p>
          </li>
        ))}
      </ul>

      <p className="mt-14 text-sm leading-relaxed text-text-muted/80">
        Checks go to Google&apos;s Gemini (or any OpenAI-compatible model you choose), one sentence at a time. Password
        fields are skipped.
      </p>
    </AppPage>
  );
}
