//! Checkout and subscription routes (product spec 1.2, 3.3, 3.4).
//!
//! Both ways to pay start the same thing: a subscription to the chosen tier
//! and interval that renews until cancelled. RamWarden plans start with a
//! 14-day trial, once per account; Pro, and an account that had its trial, is
//! charged at once.
//!
//! - **Base**: the server builds the wallet's transactions
//!   ([`crate::checkout`]); the chain watcher records what the contract did.
//! - **Card**: Stripe Checkout in subscription mode ([`crate::stripe`]); the
//!   signed webhook records what Stripe did.
//!
//! - **THORChain**: any coin, swapped to USDC on Base ([`crate::thorchain`]).
//!   Prepaid, one period per payment; the swap watcher records it.
//!
//! No route changes an account by itself. Only the watcher and the
//! webhook do, from what actually happened, so `status` never says "active"
//! for a checkout that was abandoned.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use ramwarden_cloud::model::{
    Account, BillingMethod, BillingUpdate, Identity, Interval, Payment, PaymentStatus, Status, Tier,
};
use ramwarden_cloud::store::{new_id, random_bytes};
use serde::Deserialize;
use serde_json::json;

use crate::accounts::{Cloud, Reply, cloud, session, storage};
use crate::checkout::{BaseChain, PlanDef, usdc_minor};
use crate::routes::{AppState, error};
use crate::stripe::{self, CheckoutRequest, Stripe};
use crate::thorchain::{self as thor, ASSETS, Thorchain, UNITS_PER_USD};
use crate::wallet::{self, Chain, iso8601};

/// The payment rails this server has configured.
#[derive(Default)]
pub struct Billing {
    pub base: Option<Arc<BaseChain>>,
    pub stripe: Option<Stripe>,
    pub thorchain: Option<Arc<Thorchain>>,
}

pub fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/v1/checkout/config", get(config))
        .route("/v1/checkout/base", post(checkout_base))
        .route("/v1/checkout/stripe", post(checkout_stripe))
        .route("/v1/checkout/solana", post(solana))
        .route("/v1/checkout/thorchain", post(checkout_thorchain))
        .route("/v1/checkout/payments/{id}", get(payment))
        .route("/v1/checkout/cancel", post(cancel))
        .route("/v1/stripe/webhook", post(webhook))
}

async fn config(State(state): State<Arc<AppState>>) -> Reply {
    let c = cloud(&state)?;
    let b = &c.billing;
    let mut json = c.plans.config_json(
        b.base.as_deref().map(|b| &b.cfg),
        b.stripe.as_ref().map(Stripe::test_mode),
    );
    json["thorchain"] = match &b.thorchain {
        Some(t) => json!({"live": t.cfg.live, "assets": ASSETS.iter().map(thor::PayAsset::json).collect::<Vec<_>>()}),
        None => serde_json::Value::Null,
    };
    Ok(Json(json).into_response())
}

#[derive(Deserialize)]
struct CheckoutReq {
    plan: u32,
    #[serde(default)]
    payer: Option<String>,
}

/// What a checkout does for this account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// Lite (or lapsed or cancelled): a new subscription.
    New,
    /// A live subscription moving up: Plus to Pro, or monthly to annual.
    Upgrade,
}

/// Whether moving from the account's live plan to `plan` is an upgrade:
/// more wardens, or the same wardens for a longer period.
pub fn is_upgrade(a: &Account, plan: &PlanDef) -> bool {
    let (Some(tier), Some(interval)) = (a.tier, a.interval) else {
        return false;
    };
    let rank = |t: Tier| if t == Tier::Pro { 1 } else { 0 };
    let longer = matches!(interval, Interval::Month | Interval::TwoMonths)
        && plan.interval() == Interval::Year;
    rank(plan.tier()) > rank(tier) || (plan.tier() == tier && longer)
}

/// The signed-in account, the plan it picked, and whether that starts or
/// upgrades a subscription. A live subscription can only move up, with the
/// method that pays for it; moving down is cancel, then subscribe when it ends.
async fn start<'a>(
    c: &'a Cloud,
    method: &Method,
    headers: &HeaderMap,
    plan: u32,
    pays_with: BillingMethod,
    now: u64,
) -> Result<(Account, &'a PlanDef, Start), Response> {
    let a = session(c, method, headers, now).await?;
    if a.developer_access {
        return Err(error(
            StatusCode::CONFLICT,
            "This developer account has complimentary access. Plan changes are managed by the operator; no payment is needed.",
        ));
    }
    let plan = c
        .plans
        .plan(plan)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "No such plan."))?;
    if !matches!(
        a.status(now),
        Some(Status::Trial | Status::Active | Status::Grace)
    ) {
        return Ok((a, plan, Start::New));
    }
    if !is_upgrade(&a, plan) {
        return Err(error(
            StatusCode::CONFLICT,
            "You're already on this plan or a bigger one. To move down, cancel; it runs to the end of what you paid for, then pick the new plan.",
        ));
    }
    if a.billing.as_ref().map(|b| b.method) != Some(pays_with) {
        let how = match a.billing.as_ref().map(|b| b.method) {
            Some(BillingMethod::Card) => "by card",
            Some(BillingMethod::Thorchain) => "ahead with crypto through THORChain",
            _ => "from your wallet on Base",
        };
        return Err(error(
            StatusCode::CONFLICT,
            &format!("Your subscription is paid {how}. Upgrade the same way."),
        ));
    }
    Ok((a, plan, Start::Upgrade))
}

fn pending(
    id: String,
    a: &Account,
    plan: &PlanDef,
    method: BillingMethod,
    payer: Option<String>,
    now: u64,
) -> Payment {
    Payment {
        id,
        account_id: a.id.clone(),
        plan: plan.id,
        method,
        status: PaymentStatus::Pending,
        reason: None,
        payer,
        created_at: now,
        external_id: None,
    }
}

async fn checkout_base(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
    Json(b): Json<CheckoutReq>,
) -> Reply {
    let c = cloud(&state)?;
    let now = (state.now)();
    let base = c.billing.base.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Paying on Base opens soon.",
        )
    })?;
    let (a, plan, kind) = start(c, &method, &headers, b.plan, BillingMethod::Base, now).await?;
    let payer = match &b.payer {
        Some(p) => Some(
            wallet::normalise(Chain::Evm, p)
                .map_err(|e| error(StatusCode::UNPROCESSABLE_ENTITY, &e))?,
        ),
        None => None,
    };
    let cap = usdc_minor(plan.approval_cents());
    let needs_approve = match &payer {
        Some(p) => base.needs_approve(p, cap).await,
        None => true,
    };
    let payment_ref = random_bytes::<32>();
    let id = hex::encode(payment_ref);
    c.store
        .create_payment(pending(
            id.clone(),
            &a,
            plan,
            BillingMethod::Base,
            payer,
            now,
        ))
        .await
        .map_err(storage)?;
    let (trial, transactions) = match kind {
        Start::New => (
            plan.trial_for(a.trial_used),
            base.cfg
                .transactions(&a.id, plan, &payment_ref, needs_approve),
        ),
        // Only the wallet paying today can send changePlan.
        Start::Upgrade => (
            false,
            base.cfg
                .change_transactions(&a.id, plan, &payment_ref, needs_approve),
        ),
    };
    Ok(Json(json!({
        "payment_id": id,
        "chain_id": base.cfg.chain_id,
        "upgrade": kind == Start::Upgrade,
        "payer": (kind == Start::Upgrade).then(|| a.billing.as_ref().map(|b| b.reference.clone())).flatten(),
        "trial": trial,
        "approval_usd": plan.approval_cents() as f64 / 100.0,
        "transactions": transactions,
    }))
    .into_response())
}

async fn checkout_stripe(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
    Json(b): Json<CheckoutReq>,
) -> Reply {
    let c = cloud(&state)?;
    let now = (state.now)();
    let s = c.billing.stripe.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Card payments open soon. Pay with USDC on Base.",
        )
    })?;
    let (a, plan, kind) = start(c, &method, &headers, b.plan, BillingMethod::Card, now).await?;
    let id = new_id();
    // Persist before Stripe can charge or deliver a webhook.
    c.store
        .create_payment(pending(
            id.clone(),
            &a,
            plan,
            BillingMethod::Card,
            None,
            now,
        ))
        .await
        .map_err(storage)?;
    if kind == Start::Upgrade {
        // The card on file pays the difference now; the webhook moves the tier.
        let sub = a
            .billing
            .as_ref()
            .map(|b| b.reference.clone())
            .unwrap_or_default();
        s.change_plan(&sub, plan, &a.id, &id).await.map_err(|e| {
            tracing::error!("{e}");
            error(
                StatusCode::BAD_GATEWAY,
                "The upgrade did not go through. Try again in a minute.",
            )
        })?;
        return Ok(
            Json(json!({"payment_id": id, "upgrade": true, "url": null, "trial": false}))
                .into_response(),
        );
    }
    let email = match &a.identity {
        Identity::Email { email } => Some(email.as_str()),
        Identity::Wallet { .. } | Identity::Github { .. } => None,
    };
    let done = format!("{}/account.html?checkout=done&payment={id}", c.site.origin);
    let back = format!("{}/account.html?checkout=cancelled", c.site.origin);
    let req = CheckoutRequest {
        account_id: &a.id,
        payment_id: &id,
        plan,
        email,
        trial: plan.trial_for(a.trial_used),
        success_url: &done,
        cancel_url: &back,
    };
    let url = s.checkout(&req).await.map_err(|e| {
        tracing::error!("{e}");
        error(
            StatusCode::BAD_GATEWAY,
            "Card checkout could not start. Try again in a minute.",
        )
    })?;
    Ok(Json(json!({"payment_id": id, "upgrade": false, "url": url, "trial": plan.trial_for(a.trial_used)})).into_response())
}

#[derive(Deserialize)]
struct ThorReq {
    plan: u32,
    asset: String,
}

/// Any coin through THORChain. Without the live flag this is a price
/// preview: no payment is created and no deposit address is shown.
async fn checkout_thorchain(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
    Json(b): Json<ThorReq>,
) -> Reply {
    let c = cloud(&state)?;
    let now = (state.now)();
    let t = c.billing.thorchain.as_ref().ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "Paying with other coins opens soon."))?;
    let a = session(c, &method, &headers, now).await?;
    if a.developer_access {
        return Err(error(StatusCode::CONFLICT, "This developer account has complimentary access. No payment is needed."));
    }
    let plan = c.plans.plan(b.plan).ok_or_else(|| error(StatusCode::NOT_FOUND, "No such plan."))?;
    let asset = thor::pay_asset(&b.asset).ok_or_else(|| error(StatusCode::UNPROCESSABLE_ENTITY, "That coin isn't offered."))?;
    // A renewing subscription would keep charging on top of prepaid time.
    if matches!(a.status(now), Some(Status::Trial | Status::Active | Status::Grace))
        && a.billing.as_ref().is_some_and(|x| x.method != BillingMethod::Thorchain)
    {
        return Err(error(StatusCode::CONFLICT, "Your plan renews by itself. Cancel it first; you can pay ahead with any coin once it ends."));
    }
    if a.status(now).is_some_and(|s| s != Status::Lapsed) && a.tier.is_some_and(|tier| tier == Tier::Pro && plan.tier() != Tier::Pro) {
        return Err(error(StatusCode::CONFLICT, "You're on Pro until your paid time ends. Renew Pro, or pick Plus after it ends."));
    }
    let price_units = thor::plan_cents(plan) * (UNITS_PER_USD / 100);
    let q = t.quote_for(asset, price_units).await.map_err(|e| {
        tracing::warn!("thorchain quote: {e}");
        error(StatusCode::BAD_GATEWAY, &format!("No THORChain quote right now: {e}"))
    })?;
    let common = json!({
        "asset": asset.json(),
        "amount": asset.display(q.amount),
        "usd": format!("{}.{:02}", thor::plan_cents(plan) / 100, thor::plan_cents(plan) % 100),
        "days": plan.days,
        "swap_seconds": q.seconds,
        "renews": false,
    });
    if !t.cfg.live {
        let mut v = common;
        v["preview"] = json!(true);
        return Ok(Json(v).into_response());
    }
    // A free price limit is this payment's id.
    let mut limit = 0;
    for _ in 0..8 {
        let tag = u64::from_le_bytes(random_bytes::<8>()) % 999_999 + 1;
        let candidate = thor::limit_for(price_units, q.outbound_fee, tag);
        if c.store.payment(&thor::payment_id(candidate)).await.map_err(storage)?.is_none() {
            limit = candidate;
            break;
        }
    }
    if limit == 0 {
        return Err(error(StatusCode::SERVICE_UNAVAILABLE, "Try again in a moment."));
    }
    let id = thor::payment_id(limit);
    c.store.create_payment(pending(id.clone(), &a, plan, BillingMethod::Thorchain, None, now)).await.map_err(storage)?;
    let memo = t.cfg.memo(limit);
    let mut v = common;
    v["preview"] = json!(false);
    v["payment_id"] = json!(id);
    v["inbound_address"] = json!(q.inbound_address);
    v["memo"] = json!(memo);
    v["expires_at"] = json!(iso8601(q.expiry));
    v["chain_id"] = json!(asset.evm_chain);
    v["transactions"] = json!(t.transaction(asset, &q, &memo).into_iter().collect::<Vec<_>>());
    Ok(Json(v).into_response())
}

async fn solana(State(state): State<Arc<AppState>>) -> Reply {
    cloud(&state)?;
    Err(error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Paying on Solana opens soon. Pay with USDC on Base, or by card.",
    ))
}

/// The page polls this after the wallet sends, or after Stripe redirects
/// back, until it is confirmed.
async fn payment(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Reply {
    let c = cloud(&state)?;
    let now = (state.now)();
    let a = session(c, &method, &headers, now).await?;
    let p = c
        .store
        .payment(&id)
        .await
        .map_err(storage)?
        .filter(|p| p.account_id == a.id)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "No such payment on this account."))?;
    let until = a.served_until(now);
    Ok(Json(json!({
        "id": p.id,
        "plan": p.plan,
        "method": p.method,
        "status": p.status,
        "reason": p.reason,
        "account_status": a.status(now).map(|s| s.as_str()),
        "tier": a.tier.map(|t| t.as_str()),
        "trial_ends_at": a.trial_ends_at.filter(|&t| t > 0).map(iso8601),
        "entitlement_until": (until > now).then(|| iso8601(until)),
    }))
    .into_response())
}

/// Stops renewal. On Base only the paying wallet can, so this returns the
/// transaction for it to send; a card subscription is cancelled here.
/// Either way service runs to `paid_until`.
async fn cancel(State(state): State<Arc<AppState>>, method: Method, headers: HeaderMap) -> Reply {
    let c = cloud(&state)?;
    let now = (state.now)();
    let a = session(c, &method, &headers, now).await?;
    let nothing = || error(StatusCode::CONFLICT, "There is no subscription to cancel.");
    let billing = a
        .billing
        .as_ref()
        .filter(|_| !a.cancelled && a.tier.is_some())
        .ok_or_else(nothing)?;
    match billing.method {
        BillingMethod::Base => {
            let base = c.billing.base.as_ref().ok_or_else(|| {
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Base is not configured on this server.",
                )
            })?;
            Ok(Json(json!({
                "chain_id": base.cfg.chain_id,
                "payer": billing.reference,
                "transactions": [base.cfg.cancel_transaction(&a.id)],
            }))
            .into_response())
        }
        BillingMethod::Card => {
            let s = c.billing.stripe.as_ref().ok_or_else(|| {
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Card payments are not configured on this server.",
                )
            })?;
            s.cancel_at_period_end(&billing.reference)
                .await
                .map_err(|e| {
                    tracing::error!("{e}");
                    error(
                        StatusCode::BAD_GATEWAY,
                        "The cancellation did not go through. Try again in a minute.",
                    )
                })?;
            let u = BillingUpdate {
                cancelled: Some(true),
                ..Default::default()
            };
            let a = c
                .store
                .update_billing(&a.id, &u)
                .await
                .map_err(storage)?
                .ok_or_else(nothing)?;
            Ok(
                Json(json!({"cancelled": true, "service_until": a.paid_until.map(iso8601)}))
                    .into_response(),
            )
        }
        // Prepaid: recorded as not renewing from the start.
        BillingMethod::Solana | BillingMethod::Thorchain => Err(nothing()),
    }
}

/// Stripe's webhook. The signature is checked on the raw body before it is
/// parsed; anything unsigned, stale or for an unknown account is dropped.
async fn webhook(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(c) = cloud(&state) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(s) = &c.billing.stripe else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let now = (state.now)();
    let sig = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !s.verify(sig, &body, now) {
        tracing::warn!("stripe webhook with a bad signature");
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(event) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((account_id, update)) = stripe::update_from_event(&event, &c.plans) else {
        return StatusCode::OK.into_response();
    };
    match c.store.update_billing(&account_id, &update).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            tracing::warn!(account = %account_id, "stripe event for an unknown account");
            return StatusCode::OK.into_response();
        }
        // Stripe retries a non-2xx for three days.
        Err(e) => return storage(e),
    }
    if let Some((pid, sub)) = stripe::confirmed_payment(&event)
        && let Ok(Some(p)) = c.store.payment(pid).await
        && p.account_id == account_id
        && let Err(e) = c.store.confirm_payment(pid, sub).await
    {
        return storage(e);
    }
    tracing::info!(account = %account_id, kind = %event["type"].as_str().unwrap_or(""), "stripe event recorded");
    StatusCode::OK.into_response()
}
