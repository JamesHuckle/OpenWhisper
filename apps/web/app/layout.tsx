import type { Metadata } from "next";
import { Inter } from "next/font/google";
import "./globals.css";
import { MARK_VISITOR_PLATFORM_SCRIPT } from "@/lib/visitor-platform";

// Next downloads Inter at build time and serves it from this site, so text
// shows without waiting on Google's servers and visitors' IPs stay with us.
const inter = Inter({
  subsets: ["latin"],
  weight: ["400", "500", "600", "700", "800"],
  display: "swap",
  variable: "--font-inter",
});

const socialPreview = {
  title: "OpenWhisper — Voice to text, everywhere",
  description:
    "A tiny floating microphone that transcribes your speech in real-time and pastes it into any app.",
};

export const metadata: Metadata = {
  title: socialPreview.title,
  description: `${socialPreview.description} Hold Ctrl+Space to record, release to finish. Powered by OpenAI.`,
  openGraph: { ...socialPreview, type: "website" },
  twitter: { ...socialPreview, card: "summary_large_image" },
};

export default function RootLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    // The script below marks a Mac visitor on <html> before React loads, so React is told to expect it.
    <html lang="en" className={`dark ${inter.variable}`} suppressHydrationWarning>
      <head>
        <script dangerouslySetInnerHTML={{ __html: MARK_VISITOR_PLATFORM_SCRIPT }} />
      </head>
      <body className="min-h-screen antialiased">{children}</body>
    </html>
  );
}
