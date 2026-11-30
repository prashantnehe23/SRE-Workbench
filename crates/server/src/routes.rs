//! The route table: the single list of API operations the server registers. A test requires it to
//! equal the operations in `api/openapi.yaml`, in both directions.

/// One API operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// Upper-case HTTP method.
    pub method: &'static str,
    /// Path template, as in `openapi.yaml` (`{name}` for parameters).
    pub path: &'static str,
    /// The operation's `operationId`.
    pub operation_id: &'static str,
}

const fn r(method: &'static str, path: &'static str, operation_id: &'static str) -> Route {
    Route {
        method,
        path,
        operation_id,
    }
}

/// Every operation in the API contract.
pub const ROUTES: &[Route] = &[
    r(
        "GET",
        "/api/projects/{projectId}/slis/{sliId}/slo-target",
        "evaluateSloTarget",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/service-map",
        "getServiceMap",
    ),
    r("GET", "/api/projects/{projectId}/steps", "listSteps"),
    r(
        "POST",
        "/api/projects/{projectId}/steps/{step}/approve",
        "approveStep",
    ),
    r("GET", "/api/settings/providers", "listProviders"),
    r("GET", "/api/settings/models", "getModelCatalogue"),
    r(
        "PUT",
        "/api/settings/providers/{providerId}/key",
        "putProviderKey",
    ),
    r(
        "DELETE",
        "/api/settings/providers/{providerId}/key",
        "deleteProviderKey",
    ),
    r(
        "POST",
        "/api/settings/providers/{providerId}/verify",
        "verifyProviderKey",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/model-config",
        "getModelConfig",
    ),
    r(
        "PUT",
        "/api/projects/{projectId}/model-config",
        "putModelConfig",
    ),
    r("GET", "/api/projects", "listProjects"),
    r("POST", "/api/projects", "createProject"),
    r("GET", "/api/projects/{projectId}", "getProject"),
    r("GET", "/api/projects/{projectId}/journey", "getJourney"),
    r(
        "PUT",
        "/api/projects/{projectId}/journey",
        "describeJourney",
    ),
    r(
        "PATCH",
        "/api/projects/{projectId}/journey/steps/{position}",
        "updateJourneyStep",
    ),
    r("GET", "/api/projects/{projectId}/stages", "listStages"),
    r(
        "GET",
        "/api/projects/{projectId}/stages/{stage}",
        "getStage",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/stages/{stage}/start",
        "startStage",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/stages/{stage}/result",
        "getStageResult",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/stages/{stage}/approve",
        "approveStage",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/stages/{stage}/reject",
        "rejectStage",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/graph/topology",
        "getTopology",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/components",
        "listComponents",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/components/{componentId}",
        "getComponent",
    ),
    r(
        "PUT",
        "/api/projects/{projectId}/rules/{ruleId}",
        "updateRule",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/rules/{ruleId}/reject",
        "rejectRule",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/service-view",
        "getServiceView",
    ),
    r(
        "PUT",
        "/api/projects/{projectId}/service-view/{serviceId}/override",
        "overrideServiceLabel",
    ),
    r("GET", "/api/projects/{projectId}/fmea", "getFmea"),
    r(
        "PATCH",
        "/api/projects/{projectId}/fmea/{failureModeId}",
        "updateFmeaScores",
    ),
    r("GET", "/api/projects/{projectId}/slis", "listSlis"),
    r(
        "PATCH",
        "/api/projects/{projectId}/slis/{sliId}",
        "updateSli",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/slis/{sliId}/evidence-trail",
        "getEvidenceTrail",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/slis/{sliId}/slo-options",
        "getSloOptions",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/simulations",
        "createSimulation",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/simulations/{simulationId}",
        "getSimulation",
    ),
    r("GET", "/api/projects/{projectId}/slos", "listSlos"),
    r("POST", "/api/projects/{projectId}/slos", "createSlo"),
    r("GET", "/api/projects/{projectId}/slos/{sloId}", "getSlo"),
    r(
        "GET",
        "/api/projects/{projectId}/slos/{sloId}/policy-draft",
        "getPolicyDraft",
    ),
    r(
        "POST",
        "/api/projects/{projectId}/slos/{sloId}/policy-approval",
        "approveSloPolicy",
    ),
    r(
        "PATCH",
        "/api/projects/{projectId}/slos/{sloId}",
        "updateSlo",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/slos/{sloId}/export",
        "exportSlo",
    ),
    r("GET", "/api/projects/{projectId}/dashboard", "getDashboard"),
    r(
        "GET",
        "/api/projects/{projectId}/evidence/{evidenceId}",
        "getEvidence",
    ),
    r("GET", "/api/projects/{projectId}/runs", "listRuns"),
    r("GET", "/api/projects/{projectId}/runs/{runId}", "getRun"),
    r(
        "PATCH",
        "/api/projects/{projectId}/runs/{runId}",
        "updateRun",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/runs/{runId}/metrics",
        "getRunMetrics",
    ),
];
