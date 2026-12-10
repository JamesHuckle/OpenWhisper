import { ANDROID_DOWNLOAD_URL, MAC_DOWNLOAD_URL, WINDOWS_DOWNLOAD_URL } from "@/lib/config";
import { AndroidIcon, AppleIcon, DownloadIcon, WindowsIcon } from "./icons";

export type DownloadPlatform = "windows" | "mac" | "android";

const PLATFORMS = {
  windows: { href: WINDOWS_DOWNLOAD_URL, label: "Download for Windows", Icon: WindowsIcon, iconSize: "h-4 w-4" },
  mac: { href: MAC_DOWNLOAD_URL, label: "Download for Mac", Icon: AppleIcon, iconSize: "h-5 w-5" },
  android: { href: ANDROID_DOWNLOAD_URL, label: "Download for Android", Icon: AndroidIcon, iconSize: "h-5 w-5" },
};

/** Who sees a button: everyone, Mac visitors only, or everyone but Mac visitors (see lib/visitor-platform.ts). */
const SHOWN_TO = {
  everyone: "inline-flex",
  mac: "hidden on-mac:inline-flex",
  "not-mac": "inline-flex on-mac:hidden",
};

/** A download link; the main one is filled in the accent colour, the others outlined. */
export function DownloadButton({
  size = "lg",
  platform = "windows",
  main = platform === "windows",
  shownTo = "everyone",
  href,
}: {
  size?: "lg" | "sm";
  platform?: DownloadPlatform;
  main?: boolean;
  shownTo?: keyof typeof SHOWN_TO;
  /** Another app's file for this platform; OpenWhisper's by default. */
  href?: string;
}) {
  const isLarge = size === "lg";
  const { label, Icon, iconSize, ...defaults } = PLATFORMS[platform];

  return (
    <a
      href={href ?? defaults.href}
      className={`
        ${SHOWN_TO[shownTo]}
        group relative items-center justify-center gap-3
        rounded-xl font-semibold
        transition-all duration-200
        active:scale-[0.98]
        ${
          main
            ? "bg-accent text-black hover:bg-accent-hover hover:shadow-[0_0_40px_var(--color-accent-glow)]"
            : "border border-accent/60 bg-bg-elevated text-text hover:border-accent hover:bg-accent/10 hover:shadow-[0_0_40px_var(--color-accent-glow)]"
        }
        ${isLarge ? "px-8 py-4 text-lg" : "px-6 py-3 text-base"}
      `}
    >
      <DownloadIcon className={`h-5 w-5 ${main ? "text-black" : "text-accent"}`} />
      {label}
      <Icon className={`${iconSize} ${main ? "text-black/60" : "text-accent"}`} />
    </a>
  );
}
