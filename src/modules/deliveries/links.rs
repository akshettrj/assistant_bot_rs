//! Recognising delivery tracking links and turning them into an [`OrderRef`].
//!
//! Pure and provider-independent, so it is unit-tested without any network.
//! The shapes come from the apps' deep-link routers (see
//! `docs/plans/deliveries.md`): Zomato's links carry the order's code
//! directly, while the Blinkit family's short links are resolved by their
//! servers, so those arrive here as [`OrderRef::unresolved`].

use url::Url;

use super::model::OrderRef;

pub const ZOMATO: &str = "zomato";
pub const BLINKIT: &str = "blinkit";
pub const BISTRO: &str = "bistro";

/// Hosts (as suffixes) that only ever belong to one provider.
const ZOMATO_HOSTS: &[&str] = &["zoma.to", "zomato.com"];
const BLINKIT_HOSTS: &[&str] = &[
    "blinkit.com",
    "blinkit.link",
    "link.blinkit.com",
    "blinkit.onelink.me",
    "blinit.onelink.me",
];
const BISTRO_HOSTS: &[&str] = &["bistro.blinkit.com", "link.bistro.ltd", "bistro.onelink.me"];
/// Short-link host shared by Blinkit and Bistro; only a redirect tells them
/// apart, so a `b8.to` link is unresolved and defaults to Blinkit.
const BLINKIT_FAMILY_HOSTS: &[&str] = &["b8.to"];

/// The first delivery order a URL points at, if any.
pub fn detect(url: &Url) -> Option<OrderRef> {
    parse_zomato(url).or_else(|| parse_blinkit_family(url))
}

/// Whether `host` is, or is a subdomain of, one of `suffixes`.
fn host_matches(host: &str, suffixes: &[&str]) -> bool {
    let host = host.trim_start_matches("www.");
    suffixes
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

fn segments(url: &Url) -> Vec<String> {
    url.path_segments()
        .map(|parts| {
            parts
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Zomato: the web app's tracking page
/// `https://www.zomato.com/<city>/<restaurant>/order/<code>`, the share link
/// `https://zoma.to/t/<code>`, `https://zomato.com/delivery/<code>`, and the
/// `zomato://t/<code>` / `zomato://delivery/<code>` deep links. The code is
/// the order's `hashId` (the tracking page's, confirmed live; the share
/// link's has the same shape).
pub fn parse_zomato(url: &Url) -> Option<OrderRef> {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or_default();

    // Custom schemes put the action in the host: zomato://t/<code>.
    if matches!(scheme, "zomato" | "zomatodelivery") {
        let action = host;
        let code = segments(url).into_iter().next()?;
        if matches!(action, "t" | "delivery") && !code.is_empty() {
            return Some(OrderRef::new(ZOMATO, code));
        }
        return None;
    }

    if matches!(scheme, "http" | "https") && host_matches(host, ZOMATO_HOSTS) {
        let parts = segments(url);
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        return match parts.as_slice() {
            ["t" | "delivery", code] if !code.is_empty() => Some(OrderRef::new(ZOMATO, *code)),
            // The web app's tracking page: /<city>/<restaurant>/order/<code>
            // (without a code it's the restaurant's menu).
            [_, _, "order", code] if is_order_code(code) => Some(OrderRef::new(ZOMATO, *code)),
            _ => None,
        };
    }

    None
}

/// A Zomato order code (`hashId`): 8 letters and digits.
fn is_order_code(code: &str) -> bool {
    code.len() == 8 && code.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The Blinkit family (Blinkit and Bistro share an app). Their tracking links
/// are short links the server resolves, so we recognise the provider from the
/// host but leave the order id to be resolved at fetch time.
pub fn parse_blinkit_family(url: &Url) -> Option<OrderRef> {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or_default();

    if scheme == "bistro" {
        return Some(bistro_from(url));
    }
    if matches!(scheme, "blinkit" | "grofers") {
        return Some(blinkit_from(url));
    }

    if matches!(scheme, "http" | "https") {
        if host_matches(host, BISTRO_HOSTS) {
            return Some(bistro_from(url));
        }
        if host_matches(host, BLINKIT_HOSTS) {
            return Some(blinkit_from(url));
        }
        if host_matches(host, BLINKIT_FAMILY_HOSTS) {
            // Ambiguous: a redirect decides. Default to Blinkit, flag it so
            // the resolver re-checks where it lands.
            return Some(blinkit_from(url).with_param("family", "true"));
        }
    }

    None
}

fn blinkit_from(url: &Url) -> OrderRef {
    resolved_or_unresolved(BLINKIT, url)
}

fn bistro_from(url: &Url) -> OrderRef {
    resolved_or_unresolved(BISTRO, url)
}

/// The order a Blinkit-family link names: the web app's tracking page
/// (`/account/orders/track/<cart_id>/<order_id>`) or a deeplink carrying
/// `order_id` (and `cart_id`) in its query (`grofers://track-order?…`).
/// Anything else (a short link) is left unresolved with the link kept.
fn resolved_or_unresolved(provider: &str, url: &Url) -> OrderRef {
    let parts = segments(url);
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    if let ["account", "orders", "track", cart_id, order_id] = parts.as_slice() {
        return OrderRef::new(provider, *order_id).with_param("cart_id", *cart_id);
    }
    if let Some(order_id) = query(url, "order_id") {
        let order = OrderRef::new(provider, order_id);
        return match query(url, "cart_id") {
            Some(cart_id) => order.with_param("cart_id", cart_id),
            None => order,
        };
    }
    OrderRef::unresolved(provider, url.as_str())
}

fn query(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(link: &str) -> Option<OrderRef> {
        detect(&Url::parse(link).expect("a test link parses"))
    }

    #[test]
    fn zomato_short_link_carries_the_order_id() {
        let order = parse("https://zoma.to/t/PxGjqMly").unwrap();
        assert_eq!(order.provider, ZOMATO);
        assert_eq!(order.id, "PxGjqMly");
        assert!(!order.is_unresolved());
    }

    #[test]
    fn zomato_variants() {
        for link in [
            "https://www.zomato.com/t/ABC123",
            "https://zomato.com/delivery/ABC123",
            "zomato://t/ABC123",
            "zomato://delivery/ABC123",
        ] {
            let order = parse(link).unwrap_or_else(|| panic!("{link} should parse"));
            assert_eq!(
                (order.provider.as_str(), order.id.as_str()),
                (ZOMATO, "ABC123")
            );
        }
    }

    #[test]
    fn the_zomato_tracking_page_carries_the_order_code() {
        let order =
            parse("https://www.zomato.com/ncr/spice-route-sector-1/order/Ab12Cd34").unwrap();
        assert_eq!(
            (order.provider.as_str(), order.id.as_str()),
            (ZOMATO, "Ab12Cd34")
        );
    }

    #[test]
    fn blinkit_links_are_recognised_and_left_to_resolve() {
        for link in [
            "https://blinkit.link/abcd",
            "https://link.blinkit.com/xyz",
            "https://blinkit.onelink.me/ABCD/9ngH",
            "blinkit://order/tracking",
        ] {
            let order = parse(link).unwrap_or_else(|| panic!("{link} should parse"));
            assert_eq!(order.provider, BLINKIT);
            assert!(order.is_unresolved(), "{link}");
            assert_eq!(order.params.get("url").map(String::as_str), Some(link));
        }
    }

    #[test]
    fn bistro_links_are_recognised() {
        for link in [
            "https://bistro.blinkit.com/t/xyz",
            "https://link.bistro.ltd/abcd",
            "https://bistro.onelink.me/XX/RgTe",
            "bistro://order/tracking",
        ] {
            let order = parse(link).unwrap_or_else(|| panic!("{link} should parse"));
            assert_eq!(order.provider, BISTRO, "{link}");
        }
    }

    #[test]
    fn a_blinkit_family_order_id_in_the_query_resolves() {
        let order = parse("https://link.blinkit.com/x?order_id=98765").unwrap();
        assert_eq!(order.id, "98765");
        assert!(!order.is_unresolved());
    }

    #[test]
    fn blinkit_web_and_deeplinks_carry_the_cart() {
        for link in [
            "https://blinkit.com/account/orders/track/222/111",
            "grofers://track-order?cart_id=222&order_id=111",
            "blinkit://track-order?cart_id=222&order_id=111",
        ] {
            let order = parse(link).unwrap_or_else(|| panic!("{link} should parse"));
            assert_eq!(
                (order.provider.as_str(), order.id.as_str()),
                (BLINKIT, "111")
            );
            assert_eq!(order.param("cart_id"), Some("222"), "{link}");
        }
    }

    #[test]
    fn the_shared_short_host_is_flagged_ambiguous() {
        let order = parse("https://b8.to/xYz9").unwrap();
        assert_eq!(order.provider, BLINKIT);
        assert_eq!(order.params.get("family").map(String::as_str), Some("true"));
    }

    #[test]
    fn non_delivery_links_are_ignored() {
        for link in [
            "https://zomato.com/mumbai/restaurants",
            "https://www.zomato.com/ncr/spice-route-sector-1/order",
            "https://www.zomato.com/ncr/spice-route-sector-1/order/not-a-code",
            "https://zoma.to/r/123456",
            "https://zomato.com.evil.test/t/ABC",
            "https://example.com/t/ABC",
            "https://maps.google.com/?q=food",
        ] {
            assert!(parse(link).is_none(), "{link} should not be an order");
        }
    }
}
