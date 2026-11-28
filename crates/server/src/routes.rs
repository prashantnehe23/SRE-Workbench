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
    r("GET", "/api/projects", "listProjects"),
    r("POST", "/api/projects", "createProject"),
    r("GET", "/api/projects/{projectId}", "getProject"),
    r("GET", "/api/projects/{projectId}/journeys", "listJourneys"),
    r(
        "POST",
        "/api/projects/{projectId}/journeys",
        "createJourney",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/journeys/{journeyId}",
        "getJourney",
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
        "/api/projects/{projectId}/journeys/{journeyId}/service-view",
        "getServiceView",
    ),
    r(
        "PUT",
        "/api/projects/{projectId}/journeys/{journeyId}/service-view/{serviceId}/override",
        "overrideServiceLabel",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/journeys/{journeyId}/fmea",
        "getFmea",
    ),
    r(
        "PATCH",
        "/api/projects/{projectId}/journeys/{journeyId}/fmea/{failureModeId}",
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
        "PATCH",
        "/api/projects/{projectId}/slos/{sloId}",
        "updateSlo",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/slos/{sloId}/export",
        "exportSlo",
    ),
    r(
        "GET",
        "/api/projects/{projectId}/journeys/{journeyId}/dashboard",
        "getDashboard",
    ),
    r("GET", "/api/projects/{projectId}/metrics", "getMetrics"),
];
