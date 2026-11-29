//! Only provider-issued DashScope OSS video artifact URLs can cross this boundary.
use url::Url;

/// A private bearer URL: deliberately no `Debug`, display or serialization.
#[derive(Clone)]
pub struct OssVideoUrl(Url);

impl OssVideoUrl {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 4096
            || raw
                .bytes()
                .any(|b| !(0x21..=0x7e).contains(&b) || b == b'\\')
        {
            return None;
        }
        let authority = raw
            .strip_prefix("https://")?
            .split(['/', '?', '#'])
            .next()?;
        let url = Url::parse(raw).ok()?;
        // Compare the raw authority to reject credentials, explicit ports and
        // normalization tricks, including spellings that Url would repair.
        if authority != url.host_str()? || url.fragment().is_some() || url.path() == "/" {
            return None;
        }
        let (bucket, endpoint) = authority.strip_suffix(".aliyuncs.com")?.split_once('.')?;
        let dashscope_bucket = matches!(bucket, "dashscope-result" | "dashscope-result-bj")
            || bucket.strip_prefix("dashscope-").is_some_and(|suffix| {
                suffix.len() == 4
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
        if !dashscope_bucket || !matches!(endpoint, "oss-accelerate" | "oss-cn-beijing") {
            return None;
        }
        // OSS, not the gateway, verifies the signature and expiry. Require a
        // signed carrier and forward it unchanged without any other secrets.
        if !url.query_pairs().any(|(name, value)| {
            matches!(name.as_ref(), "Signature" | "x-oss-signature") && !value.is_empty()
        }) {
            return None;
        }
        Some(Self(url))
    }

    pub(super) fn into_url(self) -> Url {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_signed_dashscope_beijing_or_accelerated_https_artifacts_are_admitted() {
        let valid =
            "https://dashscope-a717.oss-accelerate.aliyuncs.com/jobs/a.mp4?x-oss-signature=abc";
        assert!(OssVideoUrl::parse(valid).is_some());
        assert!(
            OssVideoUrl::parse(
                "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/out.mp4?Signature=abc"
            )
            .is_some()
        );
        for invalid in [
            valid.replace("https:", "http:"),
            valid.replace("dashscope-a717", "arbitrary-bucket"),
            valid.replace("oss-accelerate", "oss-cn-beijing-internal"),
            valid.replace(".com/", ".com.other.invalid/"),
            valid.replace(".com/", ".com:443/"),
            valid.replace(".com/", ".com@127.0.0.1/"),
            valid.replace("?x-oss-signature=abc", ""),
            format!("{valid}#fragment"),
        ] {
            assert!(OssVideoUrl::parse(&invalid).is_none());
        }
    }
}
