use catscope_rust_bot::{log_debug, trader::dex::update::StateChange};

/// CustomState is for coding agents to modify. on_state_change gets every
/// pool, lending market and perp market update the bot's DexState decodes,
/// from both the low-latency and the committed account paths
/// (StateHelper::low_latency and CommitHook::on_account in state.rs).
#[derive(Debug)]
pub(crate) struct CustomState {}
impl Default for CustomState {
    fn default() -> Self {
        Self {}
    }
}
impl CustomState {
    pub(crate) fn on_state_change(change: StateChange) {
        match change {
            StateChange::Blank => {}
            StateChange::Spot {
                token_a: _token_a,
                token_b: _token_b,
                price: _price,
            } => {
                // have token_a/token_b (the pool's two mints) + price
                log_debug!("state change: {change:?}");
            }
            StateChange::Lending {
                account_id: _account_id,
                borrow_apy: _borrow_apy,
                supply_apy: _supply_apy,
                price_usd: _price_usd,
            } => {
                log_debug!("state change: {change:?}");
            }
            StateChange::Perp {
                token_a: _token_a,
                token_b: _token_b,
                mark_price_usd: _mark_price_usd,
            } => {
                log_debug!("state change: {change:?}");
            }
        };
    }
}
