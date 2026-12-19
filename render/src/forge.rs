//! The two reads the gate renderer makes of the forge: the search of every repository the credential sees, and the
//! lookup of a repository by its former name (the forge answers a redirect to the current one).
use crate::text::{quote, unquote, url_path};
use crate::Result;
use cidf::http::{Http, Method, Request};
use serde_json::Value;
use std::collections::HashSet;

pub struct Forge<'a> {
    /// Follows redirects: the search.
    pub follow: &'a dyn Http,
    /// Does not follow redirects: a 301 is the answer of the lookup of a renamed repository.
    pub nofollow: &'a dyn Http,
    /// Without a trailing slash.
    pub base: &'a str,
    pub token: &'a str,
    pub user_agent: &'a str,
}

impl Forge<'_> {
    fn get(&self, http: &dyn Http, url: &str) -> Result<cidf::http::Response> {
        let request = Request::new(Method::Get, url)
            .header("Authorization", format!("token {}", self.token))
            .header("User-Agent", self.user_agent)
            .header("Accept", "application/json");
        http.send(&request).map_err(|e| format!("GET {url}: {e}"))
    }

    /// Every repository the credential sees, 50 to a page, private ones included (`repos/search?private=true`).
    pub fn primaries(&self) -> Result<Vec<Value>> {
        let mut found = Vec::new();
        let mut page = 1;
        loop {
            let url = format!(
                "{}/api/v1/repos/search?limit=50&page={page}&private=true",
                self.base
            );
            let response = self.get(self.follow, &url)?;
            if !(200..300).contains(&response.status) {
                return Err(format!("GET {url}: HTTP Error {}", response.status));
            }
            let body = response.json().map_err(|e| format!("GET {url}: {e}"))?;
            let data = body
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("GET {url}: the answer has no `data` list"))?;
            found.extend(data.iter().cloned());
            if data.len() < 50 {
                return Ok(found);
            }
            page += 1;
        }
    }

    /// The forge's current `full_name` for a repository path (the forge answers 301 old to new), or `None` when it is gone.
    pub fn resolve_source(&self, path: &str) -> Result<Option<String>> {
        let mut current = path.to_owned();
        let mut seen = HashSet::new();
        for _ in 0..5 {
            if !seen.insert(current.clone()) {
                return Ok(None);
            }
            let url = format!("{}/api/v1/repos/{}", self.base, quote(&current, "/"));
            let response = self.get(self.nofollow, &url)?;
            match response.status {
                200..=299 => {
                    let data = response.json().map_err(|e| format!("GET {url}: {e}"))?;
                    let name = data
                        .get("full_name")
                        .and_then(Value::as_str)
                        .filter(|n| !n.is_empty());
                    return Ok(Some(name.map(str::to_owned).unwrap_or(current)));
                }
                301 | 302 | 303 | 307 | 308 => {
                    let Some(location) = response.header("location").filter(|l| !l.is_empty())
                    else {
                        return Ok(None);
                    };
                    let path_part = url_path(location);
                    let marker = "/api/v1/repos/";
                    let next = match path_part.split_once(marker) {
                        Some((_, after)) => unquote(after),
                        None => unquote(&path_part),
                    };
                    current = next.trim_matches('/').to_owned();
                }
                404 => return Ok(None),
                code => {
                    return Err(format!(
                    "github-gate-render: resolving forge source '{current}' failed: HTTP {code}"
                ))
                }
            }
        }
        Ok(None)
    }
}
