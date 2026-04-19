use serde::Deserialize;

#[derive(Deserialize, Debug)]
pub(super) struct GraphResponse<T> {
    pub(super) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(super) odata_next_link: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphDrive {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "webUrl")]
    pub(super) web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphItem {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    pub(super) last_modified: String,
    #[serde(rename = "webUrl")]
    pub(super) web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    pub(super) percentage_complete: Option<f64>,
    pub(super) status: Option<String>,
    pub(super) error: Option<serde_json::Value>,
}
