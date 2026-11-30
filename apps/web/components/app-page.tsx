import type { ReactNode } from "react";
import type { AppId } from "@/lib/apps";
import { AppIcon } from "./app-icon";
import { Footer } from "./footer";
import { Nav } from "./nav";

interface AppPageProps {
  id: AppId;
  title: string;
  subtitle: string;
  children: ReactNode;
}

/** The page of one of the other apps: top bar, the app's icon, title and subtitle, its text, footer. */
export function AppPage({ id, title, subtitle, children }: AppPageProps) {
  return (
    <>
      <Nav current={id} />
      <main className="px-6 pb-24 pt-32">
        <div className="mx-auto max-w-2xl">
          <div className="flex items-center gap-4">
            <AppIcon id={id} className="h-14 w-14 shrink-0" />
            <div>
              <h1 className="text-3xl font-bold tracking-tight sm:text-4xl">{title}</h1>
              <p className="mt-1 text-text-muted">{subtitle}</p>
            </div>
          </div>
          {children}
        </div>
      </main>
      <Footer />
    </>
  );
}
