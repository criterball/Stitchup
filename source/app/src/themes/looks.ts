//! Overall looks: the shape of the ribbon, buttons and tabs (see looks.css).
//! Separate from the colour schemes: every look works with every scheme.
//! "Standard" is the bare default.

import { useSyncExternalStore } from "react";

export type LookName = "standard" | "2010" | "toolbar" | "modern";

export const LOOKS: { name: LookName; label: string }[] = [
  { name: "standard", label: "Standard" },
  { name: "2010", label: "2010 ribbon" },
  { name: "toolbar", label: "Classic toolbar" },
  { name: "modern", label: "Modern" },
];

const KEY = "stitchup.look";
const listeners = new Set<() => void>();
let look: LookName = "standard";

export const currentLook = () => look;

export function applyLook(name: LookName) {
  look = name;
  if (name === "standard") delete document.documentElement.dataset.look;
  else document.documentElement.dataset.look = name;
  try {
    localStorage.setItem(KEY, name);
  } catch {
    /* not remembered */
  }
  listeners.forEach((f) => f());
}

export function restoreLook() {
  try {
    const saved = localStorage.getItem(KEY);
    if (LOOKS.some((l) => l.name === saved)) applyLook(saved as LookName);
  } catch {
    /* keep the default */
  }
}

export const useLook = () =>
  useSyncExternalStore(
    (f) => {
      listeners.add(f);
      return () => listeners.delete(f);
    },
    () => look,
  );

/** Commands always at hand in the looks that have a quick bar. */
export const QUICK: Partial<Record<LookName, string[]>> = {
  "2010": ["save", "undo", "redo", "print"],
  toolbar: ["open", "save", "print", "|", "undo", "redo", "|", "select", "editText", "|", "zoomOut", "zoomIn", "fitWidth", "|", "prev", "next"],
  modern: ["undo", "redo"],
};

/** Named groups of the 2010 ribbon: the first command of each group. */
export const GROUP_STARTS: Record<string, string> = {
  new: "File",
  properties: "Document",
  import: "Exchange",
  print: "Output",
  rotate: "Pages",
  headerFooter: "Layout",
  select: "Edit",
  font: "Text",
  image: "Insert",
  annType: "Text",
  annHighlight: "Mark Up",
  annNote: "Comments",
  annShape: "Insert",
  annPen: "Drawing",
  formText: "Fields",
  formDetect: "Edit",
  zoomOut: "Zoom",
  fitWidth: "Fit",
  prev: "Go To",
  spread: "Page View",
  sidebar: "Window",
  encrypt: "Protect",
  sign: "Signatures",
  annRedact: "Content",
};
