// What the viewer says to a person: a core's error in plain words.

import { tr } from "./i18n/index.ts";

/**
 * A core's error as a person reads it: the hosts' "core trapped (…):" tag
 * (what the session tells a lost core by) dropped; a host's own sentence
 * kept, an engine's raw error said as a crash.
 */
export function plainWhy(e: string): string {
  const m = /^core trapped \([^)]*\):\s*([\s\S]*)$/.exec(e);
  if (!m) return sentence(e);
  const t = m[1].trim();
  return /[.!?]$/.test(t) ? t : tr("words.engine_crashed", { why: t || tr("words.no_reason_given") });
}

/** `s` ended as a sentence (a full stop added if it has none; its first letter as written: "phitex watch" is a command's name). */
export function sentence(s: string): string {
  const t = s.trim();
  return !t || /[.!?…]$/.test(t) ? t : `${t}.`;
}
