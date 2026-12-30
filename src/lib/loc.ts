/** The page or time named in a citation, as written in chunk locations. */
export function citedPlace(loc: string): { page?: number; time?: string } {
  const page = /\bpp?\.\s*(\d+)/i.exec(loc);
  if (page) return { page: Number(page[1]) };
  return { time: /\b(?:\d+:)?\d{1,2}:\d\d\b/.exec(loc)?.[0] };
}

/** The chunk a citation's location ("p.14", "12:30", a heading) points to. */
export function findCited<T extends { loc?: string | null; text: string }>(
  chunks: T[],
  loc: string,
): T | undefined {
  const norm = (s: string) => s.toLowerCase().replace(/\s+/g, "");
  const { page, time } = citedPlace(loc);
  // Pages and times never match loosely: "p.14" contains "p.1".
  if (page !== undefined) return chunks.find((c) => norm(c.loc ?? "") === `p.${page}`);
  if (time) {
    return (
      chunks.find((c) => c.loc === time) ??
      // A time taken from inside a chunk rather than from its start.
      chunks.find((c) => c.text.includes(`[${time}]`))
    );
  }
  const want = norm(loc);
  if (!want) return undefined;
  const named = chunks.filter((c) => {
    const at = citedPlace(c.loc ?? "");
    return !!c.loc && at.page === undefined && !at.time;
  });
  return (
    named.find((c) => norm(c.loc!) === want) ??
    named.find((c) => norm(c.loc!).includes(want) || want.includes(norm(c.loc!)))
  );
}
