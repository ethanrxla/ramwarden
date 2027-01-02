//! Watch-only subset of Xynprize's TypeScript Honey Traps SDK. No verdict path.
use axum::http::HeaderMap;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::IpAddr,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

pub(super) struct Watch {
    site: String,
    secret: String,
    client: reqwest::Client,
    slots: Semaphore,
    endpoint: String,
}

pub(super) fn configured() -> Option<&'static Watch> {
    static WATCH: OnceLock<Option<Watch>> = OnceLock::new();
    WATCH
        .get_or_init(|| {
            let site = std::env::var("RAMWARDEN_XYNPRIZE_SITE_ID").ok()?;
            let secret = std::env::var("RAMWARDEN_XYNPRIZE_FORM_SECRET").ok()?;
            let suffix = secret.strip_prefix("xyf_sec_")?;
            if !(32..=64).contains(&suffix.len())
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                || site.len() != 36
                || !site.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
            {
                return None;
            }
            Some(Watch {
                site,
                secret,
                client: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_millis(800))
                    .build()
                    .ok()?,
                slots: Semaphore::new(16),
                endpoint: "https://xynprize.dev/api/v1/forms/verify".into(),
            })
        })
        .as_ref()
}

fn signer(secret: &str) -> Hmac<Sha256> {
    let key = Sha256::new()
        .chain_update(b"xynprize/form-signing/v1\0")
        .chain_update(secret)
        .finalize();
    Hmac::new_from_slice(&key).expect("HMAC accepts SHA-256 keys")
}

impl Watch {
    fn mint(&self) -> Option<String> {
        use rand::TryRngCore;
        let mut nonce = [0u8; 16];
        rand::rngs::OsRng.try_fill_bytes(&mut nonce).ok()?;
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis();
        let payload = B64.encode(format!("{}|{ms}|{}", self.site, B64.encode(nonce)));
        let mac = signer(&self.secret)
            .chain_update(&payload)
            .finalize()
            .into_bytes();
        Some(format!("{payload}.{}", B64.encode(mac)))
    }

    // Never forward arbitrary strings in the token slot.
    fn signed(&self, token: &str) -> bool {
        if token.len() > 172 {
            return false;
        }
        let Some((payload, sig)) = token.split_once('.') else {
            return false;
        };
        payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && B64.decode(sig).is_ok_and(|mac| {
                signer(&self.secret)
                    .chain_update(payload)
                    .verify_slice(&mac)
                    .is_ok()
            })
    }

    fn observation(
        &self,
        headers: &HeaderMap,
        fields: &Value,
        path: &'static str,
    ) -> Option<Value> {
        // Only enable behind an ingress that overwrites this header.
        let ip: IpAddr = headers.get("x-real-ip")?.to_str().ok()?.parse().ok()?;
        let agent = headers
            .get("user-agent")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        let agent = if agent.contains('@') {
            ""
        } else {
            &agent[..agent.len().min(256)]
        };
        let mut body = json!({"ip":ip, "user_agent":agent, "path":path,
            "trap_value": if fields["filled"] == true { "1" } else { "" }});
        if let Some(t) = fields["token"].as_str() {
            body["token"] = json!(if self.signed(t) { t } else { "invalid" });
        }
        Some(body)
    }

    pub(super) fn observe(&'static self, headers: &HeaderMap, fields: &Value, path: &'static str) {
        let Ok(slot) = self.slots.try_acquire() else {
            return;
        };
        let Some(body) = self.observation(headers, fields, path) else {
            return;
        };
        tokio::spawn(async move {
            let _slot = slot;
            let _ = self
                .client
                .post(&self.endpoint)
                .bearer_auth(&self.secret)
                .json(&body)
                .send()
                .await;
        });
    }
}

pub(super) fn with_tokens(mut reply: Value) -> Value {
    if let Some(w) = configured()
        && let (Some(chat), Some(ticket)) = (w.mint(), w.mint())
    {
        reply["watch"] = json!({"chat":chat,"ticket":ticket});
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Watch {
        Watch {
            site: "00000000-0000-4000-8000-000000000001".into(),
            secret: "fixture".into(),
            client: reqwest::Client::new(),
            slots: Semaphore::new(1),
            endpoint: String::new(),
        }
    }

    #[test]
    fn typescript_sdk_signature_and_unique_tokens() {
        let watch = fixture();
        // mintHoneyTrapToken(site, "fixture") from xynprize-honey-traps.ts.
        assert!(watch.signed("MDAwMDAwMDAtMDAwMC00MDAwLTgwMDAtMDAwMDAwMDAwMDAxfDE3OTg4NTc4MDY3OTZ8WWJORTV0ekl2UklILUU0OWxZUFNaZw.BNj3WVjuVeBDIDqGmcpA3hoaZpA43O1XbGYVLsMJLMU"));
        let token = watch.mint().unwrap();
        assert!(watch.signed(&token));
        assert_ne!(token, watch.mint().unwrap());
        let raw = B64.decode(token.split_once('.').unwrap().0).unwrap();
        let raw = String::from_utf8(raw).unwrap();
        let parts: Vec<_> = raw.split('|').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], watch.site);
        assert_eq!(parts[1].len(), 13);
        assert_eq!(B64.decode(parts[2]).unwrap().len(), 16);
    }

    #[test]
    fn only_allowlisted_metadata_leaves_support() {
        let w = fixture();
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "session=private".parse().unwrap());
        headers.insert("user-agent", "test@example.invalid".parse().unwrap());
        let fields =
            json!({"token":"private", "email":"private", "message":"private", "filled":true});
        let path = "/v1/support/chat";
        assert!(w.observation(&headers, &fields, path).is_none());
        headers.insert("x-real-ip", "192.0.2.10".parse().unwrap());
        assert_eq!(
            w.observation(&headers, &fields, path).unwrap(),
            json!({"token":"invalid","ip":"192.0.2.10","user_agent":"","path":path,"trap_value":"1"})
        );
        headers.insert("user-agent", "a".repeat(300).parse().unwrap());
        let clean = w.observation(&headers, &Value::Null, path).unwrap();
        assert_eq!(
            clean,
            json!({"ip":"192.0.2.10","user_agent":"a".repeat(256),"path":path,"trap_value":""})
        );
    }

    #[tokio::test]
    async fn slow_verifier_never_holds_up_support_or_queues_excess_requests() {
        use axum::{Json, Router, routing::post};
        use tokio::{net::TcpListener, sync::mpsc, time::timeout};
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut watch = fixture();
        watch.endpoint = format!("http://{}/verify", socket.local_addr().unwrap());
        watch.client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(800))
            .build()
            .unwrap();
        let w = Box::leak(Box::new(watch));
        let (tx, mut rx) = mpsc::channel(2);
        let app = Router::new().route(
            "/verify",
            post(move |Json(body): Json<Value>| async move {
                tx.send(body).await.unwrap();
                std::future::pending::<()>().await
            }),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "192.0.2.2".parse().unwrap());
        let fields = json!({"token": w.mint(), "filled":true, "message":"private"});
        w.observe(&headers, &fields, "/v1/support/ticket");
        w.observe(&headers, &fields, "/v1/support/chat");
        let received = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            received,
            json!({"token":fields["token"],"trap_value":"1","ip":"192.0.2.2","user_agent":"","path":"/v1/support/ticket"})
        );
        let _slot = timeout(Duration::from_secs(2), w.slots.acquire())
            .await
            .unwrap()
            .unwrap();
        assert!(rx.try_recv().is_err());
        server.abort();
    }
}
