import { GITHUB_URL, MAC_DOWNLOAD_LIVE } from "@/lib/config";
import { DownloadButton } from "./download-button";
import { GitHubIcon } from "./icons";

/**
 * OpenWhisper's downloads and the GitHub link, side by side. Windows comes first and filled in,
 * except for Mac visitors, who get the Mac download first and filled in.
 */
export function DownloadRow({ githubLabel, className = "" }: { githubLabel: string; className?: string }) {
  const mac = MAC_DOWNLOAD_LIVE.openwhisper;
  return (
    <>
      <div className={`${className} mt-10 flex flex-col items-center gap-4 sm:flex-row sm:flex-wrap sm:justify-center`}>
        {mac ? (
          <>
            <DownloadButton shownTo="not-mac" />
            <DownloadButton platform="mac" main shownTo="mac" />
            <DownloadButton main={false} shownTo="mac" />
            <DownloadButton platform="mac" shownTo="not-mac" />
          </>
        ) : (
          <DownloadButton />
        )}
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
      {mac && (
        <p className="mt-4 hidden text-sm text-text-muted on-intel-mac:block">
          This Mac has an Intel chip. OpenWhisper for Mac needs Apple silicon (M1 or later).
        </p>
      )}
    </>
  );
}
