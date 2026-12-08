// A downloaded PDF's name, the same on every host: the document's title
// where its PDF has one (the Info dictionary's /Title: \pdfinfo,
// hyperref's pdftitle; the core's `title` op reads it), else the host's
// name for the document (the main file's job, `thesis` of thesis.tex;
// Overleaf's project name), made a file name Windows, macOS and Linux all
// take. phitex watch names its downloads by the same rule
// (crates/editor/live/src/filename.rs).

/** The longest name kept: in characters, and in UTF-8 bytes (255 a name on most file systems, its extension and a browser's " (2)" after it). */
const MAX_CHARS = 120;
const MAX_BYTES = 200;

/** Windows' device names, which no file there may be named. */
const RESERVED = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;

const trim = (s: string) => s.replace(/^[ .]+|[ .]+$/g, "");

/**
 * `text` as a file name's stem: the characters a system refuses (/ \ : * ? " < > |,
 * control characters) each a space, runs of white space one space, no dots or spaces
 * at its ends, at most MAX_CHARS characters and MAX_BYTES bytes (cut at a space near
 * the end where there is one); "" where nothing is left.
 */
export function cleanName(text: string): string {
  let out = trim(text.replace(/[/\\:*?"<>|\p{Cc}\s]+/gu, " "));
  const enc = new TextEncoder();
  if ([...out].length > MAX_CHARS || enc.encode(out).length > MAX_BYTES) {
    let cut = "", n = 0, bytes = 0;
    for (const c of out) {
      const b = enc.encode(c).length;
      if (n === MAX_CHARS || bytes + b > MAX_BYTES) break;
      cut += c;
      n++;
      bytes += b;
    }
    // (a word cut in two: the name ends at the space before it, if near)
    const i = cut.lastIndexOf(" ");
    if (i >= 0 && [...cut.slice(i)].length <= 30) cut = cut.slice(0, i);
    out = trim(cut);
  }
  return RESERVED.test(out) ? `${out}_` : out;
}

/** A download's stem: `title`'s, else `fallback`'s (the job, the project), else "document"; never empty. */
export function fileStem(title: string | null | undefined, fallback: string): string {
  return cleanName(title ?? "") || cleanName(fallback) || "document";
}

/** A main file's job name, as pdflatex names its PDF: `chapters/thesis.tex` → `thesis`. */
export const jobOf = (main: string | null | undefined): string => (main ?? "").replace(/^.*[\\/]/, "").replace(/\.tex$/i, "");
