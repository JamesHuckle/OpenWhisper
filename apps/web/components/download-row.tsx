import { GITHUB_URL } from "@/lib/config";
import { DownloadButton } from "./download-button";
import { GitHubIcon } from "./icons";

/** The Windows and Android downloads and the GitHub link, side by side. */
export function DownloadRow({ githubLabel, className = "" }: { githubLabel: string; className?: string }) {
  return (
    <div className={`${className} mt-10 flex flex-col items-center gap-4 sm:flex-row sm:flex-wrap sm:justify-center`}>
      <DownloadButton />
      <DownloadButton platform="android" />
      <a
        href={GITHUB_URL}
        target="_blank"
        rel="noopener noreferrer"
        className="inline-flex items-center gap-2 rounded-xl border border-border px-6 py-4 text-sm font-medium text-text-muted transition-colors hover:border-text-muted hover:text-text"
      >
        <GitHubIcon className="h-5 w-5" />
        {githubLabel}
      </a>
    </div>
  );
}
