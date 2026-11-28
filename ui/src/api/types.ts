// Names for the generated schema types, so the rest of the UI does not spell out
// `components["schemas"][...]` everywhere. Nothing here is a hand-written API shape.
import type { components } from "./schema";

type Schemas = components["schemas"];

export type Stage = Schemas["Stage"];
export type StageStatus = Schemas["StageStatus"];
export type StageState = Schemas["StageState"];
export type Project = Schemas["Project"];
export type ApiError = Schemas["Error"];
