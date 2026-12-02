//! Streaming HTTP shared by artifact, asset and managed Java downloads.
use super::{
    error::{transient_status, DownloadError, Result},
    http::{diagnostic_url, shared_client, validate_url, HttpError},
    MAX_REDIRECT_COUNT, READ_TIMEOUT, REQUEST_TIMEOUT,
};
use crate::utils::cancellation::Cancellation;
use async_std::future::timeout;
use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, FutureExt};
use sha1::Digest;
use std::{
    collections::HashSet,
    panic::AssertUnwindSafe,
    path::Path,
    time::{Duration, Instant},
};
use surf::{Response, StatusCode, Url};

const TOTAL_TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const SLOWLORIS_GRACE: Duration = Duration::from_secs(30);
const MIN_AVERAGE_BYTES_PER_SEC: u64 = 1024;

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MovedPermanently
            | StatusCode::Found
            | StatusCode::SeeOther
            | StatusCode::TemporaryRedirect
            | StatusCode::PermanentRedirect
    )
}

pub(crate) async fn response(
    url: &str,
    https_only: bool,
    user_agent: Option<&str>,
    cancel: &Cancellation,
) -> Result<(Response, Url)> {
    let mut current = Url::parse(url).map_err(|source| DownloadError::InvalidUrl {
        url: diagnostic_url(url),
        source,
    })?;
    let mut visited = HashSet::new();

    for redirects in 0..=MAX_REDIRECT_COUNT {
        check_scheme(&current, https_only)?;
        if !visited.insert(current.clone()) {
            return Err(DownloadError::TooManyRedirects {
                url: diagnostic_url(current.as_str()),
                count: redirects,
            });
        }

        let client = shared_client().map_err(|error| DownloadError::Request {
            url: diagnostic_url(current.as_str()),
            source: error.into(),
        })?;
        let mut request = client
            .get(current.clone())
            .header("Accept-Encoding", "identity");
        if let Some(user_agent) = user_agent {
            request = request.header("User-Agent", user_agent);
        }

        let response = cancel
            .run(timeout(
                REQUEST_TIMEOUT,
                Box::pin(AssertUnwindSafe(request.send()).catch_unwind()),
            ))
            .await?
            .map_err(|_| DownloadError::Timeout {
                url: diagnostic_url(current.as_str()),
                phase: "response",
                after: REQUEST_TIMEOUT,
            })?
            .map_err(|_| DownloadError::Request {
                url: diagnostic_url(current.as_str()),
                source: surf::Error::from_str(502, "malformed HTTP response headers").into(),
            })?
            .map_err(|error| DownloadError::Request {
                url: diagnostic_url(current.as_str()),
                source: error.into(),
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok((response, current));
        }
        if !is_redirect_status(status) {
            return Err(status_error(&current, &response));
        }
        if redirects == MAX_REDIRECT_COUNT {
            return Err(DownloadError::TooManyRedirects {
                url: diagnostic_url(current.as_str()),
                count: redirects,
            });
        }

        let next = redirect_target(&current, &response)?;
        check_redirect(&current, &next, https_only)?;
        current = next;
    }
    unreachable!("redirect loop always returns at the configured maximum")
}

fn status_error(url: &Url, response: &Response) -> DownloadError {
    let status = response.status();
    if transient_status(status) {
        if let Some(after) = response
            .header("Retry-After")
            .and_then(|values| retry_after(values.last().as_str(), chrono::Utc::now()))
        {
            return DownloadError::RetryAfter {
                status,
                url: diagnostic_url(url.as_str()),
                after,
            };
        }
    }
    DownloadError::Http {
        status,
        url: diagnostic_url(url.as_str()),
    }
}

fn retry_after(value: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    const MAX_RETRY_DELAY: Duration = Duration::from_secs(120);
    let value = value.trim();
    let delay = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => chrono::DateTime::parse_from_rfc2822(value)
            .ok()?
            .signed_duration_since(now)
            .to_std()
            .unwrap_or_default(),
    };
    Some(delay.min(MAX_RETRY_DELAY))
}

fn check_scheme(url: &Url, https_only: bool) -> Result<()> {
    validate_url(url, https_only).map_err(|error| match error {
        HttpError::UnsupportedScheme => DownloadError::UnsupportedScheme {
            url: diagnostic_url(url.as_str()),
            https_only,
        },
        HttpError::UrlCredentials => DownloadError::UrlCredentials {
            url: diagnostic_url(url.as_str()),
        },
        source => DownloadError::Request {
            url: diagnostic_url(url.as_str()),
            source: source.into(),
        },
    })
}

fn check_redirect(current: &Url, target: &Url, https_only: bool) -> Result<()> {
    check_scheme(target, https_only || current.scheme() == "https")?;
    if target.scheme() == "http" && target.origin() != current.origin() {
        return Err(DownloadError::InsecureRedirect {
            url: diagnostic_url(target.as_str()),
        });
    }
    Ok(())
}

fn redirect_target(current: &Url, response: &Response) -> Result<Url> {
    let location = response
        .header("Location")
        .map(|value| value.last().as_str())
        .ok_or_else(|| DownloadError::RedirectWithoutLocation {
            url: diagnostic_url(current.as_str()),
            status: response.status(),
        })?;
    current
        .join(location)
        .map_err(|source| DownloadError::RedirectTargetInvalid {
            base: diagnostic_url(current.as_str()),
            location: "<invalid redirect>".into(),
            source,
        })
}

#[derive(Clone, Copy)]
pub(crate) enum Length {
    UpTo(u64),
    Exact(u64),
}

pub(crate) struct Stream<'a> {
    pub url: &'a str,
    pub destination: &'a Path,
    pub length: Length,
    pub cancel: &'a Cancellation,
}

impl Stream<'_> {
    pub async fn copy<D: Digest>(
        &self,
        reader: &mut (impl AsyncRead + Unpin),
        writer: &mut (impl AsyncWrite + Unpin),
        buffer: &mut [u8],
        mut progress: impl FnMut(u64),
    ) -> Result<String>
    where
        sha1::digest::Output<D>: std::fmt::LowerHex,
    {
        let mut digest = D::new();
        let mut written = 0u64;
        let started = Instant::now();
        loop {
            let elapsed = started.elapsed();
            if elapsed >= TOTAL_TRANSFER_TIMEOUT
                || (elapsed >= SLOWLORIS_GRACE
                    && written < elapsed.as_secs().saturating_mul(MIN_AVERAGE_BYTES_PER_SEC))
            {
                return Err(DownloadError::Timeout {
                    url: diagnostic_url(self.url),
                    phase: "body transfer",
                    after: elapsed,
                });
            }
            let remaining = TOTAL_TRANSFER_TIMEOUT.saturating_sub(elapsed);
            let read_window = READ_TIMEOUT.min(remaining);
            let count = self
                .cancel
                .run(timeout(read_window, reader.read(buffer)))
                .await?
                .map_err(|_| DownloadError::Timeout {
                    url: diagnostic_url(self.url),
                    phase: "body chunk",
                    after: read_window,
                })?
                .map_err(|source| DownloadError::BodyRead {
                    url: diagnostic_url(self.url),
                    source,
                })?;
            if count == 0 {
                break;
            }

            written = written.saturating_add(count as u64);
            self.length.check(self.url, written, false)?;
            self.cancel
                .run(writer.write_all(&buffer[..count]))
                .await?
                .map_err(|source| DownloadError::FileWrite {
                    path: self.destination.to_owned(),
                    source,
                })?;
            digest.update(&buffer[..count]);
            progress(written);
        }

        self.length.check(self.url, written, true)?;
        self.cancel
            .run(writer.flush())
            .await?
            .map_err(|source| DownloadError::FileWrite {
                path: self.destination.to_owned(),
                source,
            })?;
        Ok(format!("{:x}", digest.finalize()))
    }
}

impl Length {
    fn check(self, url: &str, actual: u64, complete: bool) -> Result<()> {
        match self {
            Self::UpTo(limit) if actual > limit => Err(DownloadError::SizeLimit {
                url: diagnostic_url(url),
                limit,
            }),
            Self::Exact(expected) if actual > expected || (complete && actual != expected) => {
                Err(DownloadError::SizeMismatch { expected, actual })
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_applies_to_transient_statuses_and_is_bounded() {
        let url = Url::parse("https://example.invalid/asset").unwrap();
        let mut response = http_types::Response::new(surf::StatusCode::NotFound);
        response.insert_header("Retry-After", "90");
        assert!(!status_error(&url, &response.into()).is_transient());

        let mut response = http_types::Response::new(surf::StatusCode::TooManyRequests);
        response.insert_header("Retry-After", "900");
        let error = status_error(&url, &response.into());
        assert!(error.is_transient());
        assert_eq!(error.retry_delay(Duration::ZERO), Duration::from_secs(120));

        let now = chrono::DateTime::parse_from_rfc2822("Sun, 06 Nov 1994 08:49:00 GMT")
            .unwrap()
            .to_utc();
        assert_eq!(
            retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now),
            Some(Duration::from_secs(37))
        );
    }

    #[test]
    fn resolves_relative_redirects_and_rejects_downgrade_for_https_only_downloads() {
        let base = Url::parse("https://example.invalid/dir/file").unwrap();
        let mut response = http_types::Response::new(surf::StatusCode::TemporaryRedirect);
        response.insert_header("Location", "../other");
        assert_eq!(
            redirect_target(&base, &response.into()).unwrap().as_str(),
            "https://example.invalid/other"
        );

        let mut response = http_types::Response::new(surf::StatusCode::TemporaryRedirect);
        response.insert_header("Location", "http://example.invalid/other");
        let next = redirect_target(&base, &response.into()).unwrap();
        assert!(matches!(
            check_scheme(&next, true),
            Err(DownloadError::UnsupportedScheme { .. })
        ));
        assert!(check_scheme(&next, false).is_ok());
    }

    #[test]
    fn redirects_follow_the_rules_for_https_and_configured_mirrors() {
        let https = Url::parse("https://source.invalid/file").unwrap();
        let http = Url::parse("http://source.invalid/file").unwrap();
        assert!(check_redirect(&https, &http, false).is_err());
        assert!(check_redirect(&http, &http.join("/other").unwrap(), false).is_ok());
        assert!(check_redirect(&http, &https, false).is_ok());
        let other = Url::parse("http://other.invalid/file").unwrap();
        assert!(matches!(
            check_redirect(&http, &other, false),
            Err(DownloadError::InsecureRedirect { .. })
        ));
        let cdn = Url::parse("https://cdn.invalid/file").unwrap();
        assert!(check_redirect(&https, &cdn, true).is_ok());
    }

    #[async_std::test]
    async fn oversize_chunk_is_rejected_before_write_or_progress() {
        use futures::io::Cursor;
        let policy = Stream {
            url: "https://example.invalid",
            destination: Path::new("unused"),
            length: Length::UpTo(2),
            cancel: &Cancellation::new(),
        };
        let mut writer = Cursor::new(Vec::new());
        let result = policy
            .copy::<sha1::Sha1>(&mut Cursor::new(b"abc"), &mut writer, &mut [0; 4], |_| {
                panic!("invalid chunk must not report progress")
            })
            .await;
        assert!(matches!(
            result,
            Err(DownloadError::SizeLimit { limit: 2, .. })
        ));
        assert!(writer.into_inner().is_empty());
    }
}
