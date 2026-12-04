//! The `klaviyo:check` console command.
use laravel::console::{Console, command};
use laravel::container::Inject;

use crate::client::Klaviyo;
use crate::error::{ApiError, Error};

/// Ask Klaviyo which account the private API key belongs to. Sends no customer data.
///
/// Exit 0: Klaviyo answered 200 with the account ID. Exit 2: the key is valid but cannot read the
/// account. Exit 1: anything else.
#[command("klaviyo:check")]
pub async fn check(console: &mut Console, klaviyo: Inject<Klaviyo>) -> laravel::Result<u8> {
    match klaviyo.account().await {
        Ok(Some(account)) => {
            console.line(format!("Klaviyo accepted the key. Account: {account}"));
            console.line(
                "This check reads the account only. To send, the key also needs: profiles:write for profiles; \
                 events:write for events; lists:write and profiles:write for list members; lists:write, \
                 profiles:write and subscriptions:write for consent changes.",
            );
            Ok(0)
        }
        Ok(None) => {
            console.error("The check failed: Klaviyo answered without an account ID.");
            Ok(1)
        }
        Err(Error::Api(ApiError { status: 403, .. }) | Error::Http { status: 403 }) => {
            console.error(
                "Klaviyo authenticated the key, but the key cannot read the account (scope accounts:read). \
                 The account and the write scopes are not confirmed.",
            );
            Ok(2)
        }
        Err(error) => {
            console.error(format!("The check failed: {error}"));
            Ok(1)
        }
    }
}
