use std::collections::HashSet;
use std::future::Future;

use anyhow::Result;

use crate::domain::package::InstalledPackage;
use crate::domain::system::SystemError;

// Keep argv bounded even when apt-mark reports a very large manual inventory.
const MAX_NAMES: usize = 1024;

pub(super) async fn read<'a, F>(
    names: &'a [&'a str],
    mut query: impl FnMut(&'a [&'a str]) -> F,
) -> Result<Vec<InstalledPackage>>
where
    F: Future<Output = Result<Vec<InstalledPackage>>>,
{
    let mut pending: Vec<_> = names.chunks(MAX_NAMES).rev().collect();
    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    while let Some(batch) = pending.pop() {
        match query(batch).await {
            // The parser already deduplicates records within one response.
            Ok(rows) if packages.is_empty() && pending.is_empty() => return Ok(rows),
            Ok(rows) => {
                for row in rows {
                    if seen.insert(row.key.clone()) {
                        packages.push(row);
                    }
                }
            }
            Err(error) => {
                // Retry only oversized metadata. Never accept a partial record.
                if batch.len() <= 1
                    || !matches!(
                        error.downcast_ref::<SystemError>(),
                        Some(SystemError::OutputLimit { program, stream: "stdout", .. })
                            if program == "dpkg-query"
                    )
                {
                    return Err(error);
                }
                let (left, right) = batch.split_at(batch.len() / 2);
                pending.extend([right, left]);
            }
        }
    }
    Ok(packages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::PackageSource;

    fn overflow(stream: &'static str) -> anyhow::Error {
        anyhow::Error::new(SystemError::OutputLimit {
            program: "dpkg-query".into(),
            stream,
            limit: 100,
        })
        .context("query dpkg metadata for manual packages")
    }

    #[tokio::test]
    async fn caps_each_query_and_skips_empty_requests() {
        let names = vec!["demo"; MAX_NAMES + 1];
        let mut lengths = Vec::new();
        for input in [&[][..], &names[..]] {
            read(input, |batch| {
                lengths.push(batch.len());
                async { Ok(vec![]) }
            })
            .await
            .unwrap();
        }
        assert_eq!(lengths, [MAX_NAMES, 1]);
    }

    #[tokio::test]
    async fn oversized_queries_are_split_without_losing_or_duplicating_architectures() {
        let mut calls = Vec::new();
        let names = ["demo", "demo:amd64", "demo:i386"];
        let packages = read(&names, |batch| {
            calls.push(batch.len());
            async move {
                if batch.len() > 1 {
                    return Err(overflow("stdout"));
                }
                let id = if batch[0] == "demo" {
                    "demo:amd64"
                } else {
                    batch[0]
                };
                Ok(vec![InstalledPackage::new(PackageSource::Apt, id)])
            }
        })
        .await
        .unwrap();
        assert_eq!(calls, [3, 1, 2, 1, 1]);
        assert_eq!(packages.len(), 2);
        assert_eq!(packages[0].key, "apt:demo:amd64");
        assert_eq!(packages[1].key, "apt:demo:i386");
    }

    #[tokio::test]
    async fn failed_subqueries_do_not_publish_partial_inventory() {
        let result = read(&["ok", "failed"], |batch| async move {
            if batch == ["ok"] {
                Ok(vec![InstalledPackage::new(PackageSource::Apt, "ok")])
            } else {
                Err(overflow("stdout"))
            }
        })
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn stderr_limits_are_never_retried() {
        let mut calls = 0;
        let result = read(&["one", "two"], |_| {
            calls += 1;
            async { Err(overflow("stderr")) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
}
