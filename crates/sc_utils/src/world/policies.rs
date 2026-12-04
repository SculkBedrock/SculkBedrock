use serde::Deserialize;

#[derive(Deserialize, Debug, Clone)]
pub struct WorldPolicies {}

impl WorldPolicies {
    pub fn new() -> Self {
        Self {}
    }
}

impl Default for WorldPolicies {
    fn default() -> Self {
        Self::new()
    }
}
