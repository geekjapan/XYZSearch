// SPDX-License-Identifier: AGPL-3.0-or-later
use std::sync::Arc;

use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::results::SearchResult;
use crate::settings::EngineConfig;

pub(crate) mod egov;
pub(crate) mod worldbank;

pub struct Official {
    meta: EngineMeta,
}

impl Official {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let category = match config.engine.as_str() {
            "egov" => "egov",
            "worldbank" => "worldbank",
            _ => return Err("invalid official engine".to_owned()),
        };
        let mut meta = EngineMeta::from_config(
            config,
            EngineDefaults {
                shortcut: category,
                timeout: 8.0,
                ..Default::default()
            },
        );
        if !config.categories.is_empty() && config.categories.as_slice() != [category] {
            return Err(format!("{category} requires its own explicit category"));
        }
        meta.categories = vec![category.to_owned()];
        Ok(Arc::new(Self { meta }))
    }
}

impl Engine for Official {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        if pageno != 1 || query.time_range.is_some() {
            return Err(EngineError::Message(
                "official records support a single page without a rolling date filter".into(),
            ));
        }
        let text = query.query_text();
        let (origin, path) = match self.engine_id() {
            "egov" => (egov::ORIGIN, egov::path(&text)?),
            "worldbank" => (
                worldbank::ORIGIN,
                worldbank::Series::from_query(&text)?.path(),
            ),
            _ => return Err(invalid()),
        };
        #[cfg(test)]
        let origin = self.meta.base_url.as_deref().unwrap_or(origin);
        Ok(EngineRequest::get(format!("{origin}{path}")).header("Accept", "application/json"))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        if response.final_url != self.build_request(query, 1)?.url {
            return Err(invalid());
        }
        let text = query.query_text();
        match self.engine_id() {
            "egov" => egov::parse(response, &text),
            "worldbank" => worldbank::Series::from_query(&text)?.parse(response),
            _ => Err(invalid()),
        }
    }
}

fn invalid() -> EngineError {
    EngineError::Parse("incomplete or mismatched official record".into())
}
