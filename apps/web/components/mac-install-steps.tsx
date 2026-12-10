import { ChevronDownIcon } from "./icons";

/**
 * How to open a Mac app that is not notarised: macOS blocks the first launch until the person clicks
 * Open Anyway in System Settings, once. Folded away until asked for.
 */
export function MacInstallSteps({ app, permissions, centred = false }: { app: string; permissions: string; centred?: boolean }) {
  const steps = [
    `Open the .dmg and drag ${app} into Applications.`,
    `Open ${app}. macOS says it could not check the app, because Apple has not notarised it. Click Done, open System Settings > Privacy & Security, click Open Anyway, then Open. You do this once.`,
    permissions,
  ];
  return (
    <details className="group mt-4 w-full max-w-md text-left text-sm text-text-muted">
      <summary className={`${centred ? "mx-auto px-3" : ""} flex w-fit cursor-pointer list-none items-center gap-1.5 rounded-lg py-1.5 transition-colors hover:text-text [&::-webkit-details-marker]:hidden`}>
        Installing on a Mac
        <ChevronDownIcon className="h-4 w-4 transition-transform duration-200 group-open:rotate-180" />
      </summary>
      <ol className="mt-3 space-y-3 rounded-2xl border border-border bg-bg-elevated/60 p-5">
        {steps.map((step, i) => (
          <li key={i} className="flex gap-3">
            <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-bg-subtle text-xs font-semibold text-text">
              {i + 1}
            </span>
            <span className="leading-relaxed">{step}</span>
          </li>
        ))}
      </ol>
    </details>
  );
}
