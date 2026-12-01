/** A homepage section's centred heading and the line under it. */
export function SectionHeading({ title, text }: { title: string; text: string }) {
  return (
    <div className="mb-16 text-center">
      <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">{title}</h2>
      <p className="mt-4 text-lg text-text-muted">{text}</p>
    </div>
  );
}
