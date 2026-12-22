// The template projects the "templates" browser project checks (see build.mjs).
export const TEMPLATE_PROJECTS = ["effect", "instrument"].flatMap((kind) =>
  ["dom", "r3f-hybrid", "r3f-full"].map((ui) => ({ name: `${kind}-${ui}`, kind, ui })),
);
