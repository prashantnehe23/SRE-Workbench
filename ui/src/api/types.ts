// Names for the generated schema types, so the rest of the UI does not spell out
// `components["schemas"][...]` everywhere. Nothing here is a hand-written API shape.
import type { components } from "./schema";

type Schemas = components["schemas"];

export type Stage = Schemas["Stage"];
export type StageStatus = Schemas["StageStatus"];
export type StageState = Schemas["StageState"];
export type Project = Schemas["Project"];
export type ApiError = Schemas["Error"];
export type ComponentList = Schemas["ComponentList"];
export type ComponentDetail = Schemas["ComponentDetail"];
export type RuleNode = Schemas["RuleNode"];
export type RuleKind = Schemas["RuleKind"];
export type EvidenceDetail = Schemas["EvidenceDetail"];
export type RuleEdited = Schemas["RuleEdited"];
export type JourneyView = Schemas["JourneyView"];
export type JourneyDescription = Schemas["JourneyDescription"];
export type JourneyKind = Schemas["JourneyKind"];
export type JourneyStep = Schemas["Step"];
export type ServiceViewData = Schemas["ServiceView"];
export type ServiceCriticality = Schemas["ServiceCriticality"];
export type CriticalityLabel = Schemas["CriticalityLabel"];
export type Fmea = Schemas["Fmea"];
export type FmeaRow = Schemas["FmeaRow"];
export type SliList = Schemas["SliList"];
export type SliView = Schemas["SliView"];
export type Simulation = Schemas["Simulation"];
export type Baseline = Schemas["Baseline"];
export type SloOptions = Schemas["SloOptions"];
export type SloOption = Schemas["SloOption"];
export type ProviderView = Schemas["ProviderView"];
export type ProviderList = Schemas["ProviderList"];
export type ModelCatalogue = Schemas["ModelCatalogue"];
export type ModelEntry = Schemas["ModelEntry"];
export type ModelConfigView = Schemas["ModelConfigView"];
export type ModelChoice = Schemas["ModelChoice"];
export type SloView = Schemas["SloView"];
export type SloList = Schemas["SloList"];
export type ApproverRole = Schemas["ApproverRole"];
export type Dashboard = Schemas["Dashboard"];
export type Marker = Schemas["Marker"];
export type SloStatus = Schemas["SloStatus"];
export type BudgetState = Schemas["BudgetState"];
export type EvidenceTrail = Schemas["EvidenceTrail"];
