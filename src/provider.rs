//! The service provider.
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

use crate::client::Klaviyo;
use crate::config::KlaviyoConfig;

/// Registers the settings and the [`Klaviyo`] service. Add it to `with_providers` in `src/app.rs`.
#[derive(Debug, Clone, Copy)]
pub struct KlaviyoServiceProvider;

impl ServiceProvider for KlaviyoServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
        app.singleton(async |app| Klaviyo::new(app.config().section::<KlaviyoConfig>().clone()));
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config().section::<KlaviyoConfig>();
        config.check().map_err(|message| laravel::abort_with(500, message))?;
        if config
            .private_api_key
            .as_deref()
            .is_some_and(|key| !key.is_empty() && !key.starts_with("pk_"))
        {
            tracing::warn!("klaviyo: KLAVIYO_PRIVATE_API_KEY does not start with pk_; is it the private key?");
        }
        Ok(())
    }
}
