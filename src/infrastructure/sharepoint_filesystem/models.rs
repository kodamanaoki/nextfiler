use serde::Deserialize;

#[derive(Deserialize, Debug)]
pub(super) struct GraphDrive {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "webUrl")]
    pub(super) web_url: Option<String>,
}
