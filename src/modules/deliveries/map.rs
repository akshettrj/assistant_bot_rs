//! The order card's map: the store, the rider and home on map tiles, drawn
//! into a PNG with `tiny-skia` (no API key, no native libraries).
//!
//! - [`Viewport`] fits the pins into the image (Web Mercator, the tiles'
//!   projection) and maps a position to a pixel; pure, so it is unit-tested;
//! - [`TileSource`] supplies 256 px tiles; [`HttpTiles`] fetches them from a
//!   tile server (OpenStreetMap by default) with a small in-memory cache, and
//!   tests use a fake;
//! - [`render`] puts it together. A tile that fails to load leaves a blank
//!   square rather than failing the map.

use std::{
    collections::{HashMap, VecDeque},
    f64::consts::PI,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::{BoxFuture, join_all};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform,
};

use super::model::{LatLon, OrderSnapshot};

pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 400;
/// The credit the tile server asks for, shown in the card's caption.
pub const ATTRIBUTION: &str = "Map © OpenStreetMap contributors";

const TILE_SIZE: f64 = 256.0;
/// Space kept between the pins and the image's edge.
const PADDING: f64 = 48.0;
const MIN_ZOOM: u8 = 3;
/// Close enough to see the streets; a lone pin is shown at this zoom.
const MAX_ZOOM: u8 = 16;
/// Tiles kept in memory (~256 KB each decoded).
const CACHE_TILES: usize = 64;
const USER_AGENT: &str = "assistant-bot (self-hosted Telegram bot; order map)";

const BACKGROUND: (u8, u8, u8) = (229, 227, 223);
const ROUTE: (u8, u8, u8, u8) = (55, 65, 81, 200);

/// What a pin marks, which sets its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    Home,
    Store,
    Rider,
}

impl Marker {
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Home => (37, 99, 235),
            Self::Store => (234, 88, 12),
            Self::Rider => (22, 163, 74),
        }
    }
}

/// The pins to draw for `snapshot`, rider last (on top).
pub fn pins(snapshot: &OrderSnapshot) -> Vec<(LatLon, Marker)> {
    [
        snapshot.home.map(|at| (at, Marker::Home)),
        snapshot.store.map(|at| (at, Marker::Store)),
        snapshot.rider_position().map(|at| (at, Marker::Rider)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// A position in Web Mercator pixels at `zoom`.
fn project(at: LatLon, zoom: u8) -> (f64, f64) {
    let scale = TILE_SIZE * f64::from(1u32 << zoom);
    let x = (at.lon + 180.0) / 360.0 * scale;
    let lat = at.lat.to_radians();
    let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / PI) / 2.0 * scale;
    (x, y)
}

/// The part of the world the image shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub zoom: u8,
    /// The image's top-left corner, in world pixels at `zoom`.
    left: f64,
    top: f64,
}

impl Viewport {
    /// The closest view that fits every point with some padding; `None`
    /// without points.
    pub fn fit(points: &[LatLon]) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        // (min x, min y, max x, max y) in world pixels.
        let bounds = |zoom: u8| {
            points.iter().map(|&at| project(at, zoom)).fold(
                (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
                |(min_x, min_y, max_x, max_y), (x, y)| {
                    (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
                },
            )
        };
        let fits = |zoom: u8| {
            let (min_x, min_y, max_x, max_y) = bounds(zoom);
            max_x - min_x <= f64::from(WIDTH) - 2.0 * PADDING
                && max_y - min_y <= f64::from(HEIGHT) - 2.0 * PADDING
        };
        let zoom = (MIN_ZOOM..=MAX_ZOOM)
            .rev()
            .find(|&zoom| fits(zoom))
            .unwrap_or(MIN_ZOOM);
        let (min_x, min_y, max_x, max_y) = bounds(zoom);
        Some(Self {
            zoom,
            // Whole pixels, so tiles land on exact pixel boundaries.
            left: ((min_x + max_x) / 2.0 - f64::from(WIDTH) / 2.0).floor(),
            top: ((min_y + max_y) / 2.0 - f64::from(HEIGHT) / 2.0).floor(),
        })
    }

    /// Where `at` falls in the image.
    pub fn pixel(&self, at: LatLon) -> (f32, f32) {
        let (x, y) = project(at, self.zoom);
        ((x - self.left) as f32, (y - self.top) as f32)
    }

    /// The tiles covering the image: `(x, y, left, top)` with the tile's
    /// position in the image. `x` wraps around the antimeridian.
    fn tiles(&self) -> Vec<(u32, u32, i32, i32)> {
        let count = 1i64 << self.zoom;
        let first_x = (self.left / TILE_SIZE).floor() as i64;
        let first_y = (self.top / TILE_SIZE).floor() as i64;
        let last_x = ((self.left + f64::from(WIDTH)) / TILE_SIZE).ceil() as i64 - 1;
        let last_y = ((self.top + f64::from(HEIGHT)) / TILE_SIZE).ceil() as i64 - 1;
        let mut tiles = Vec::new();
        for y in first_y.max(0)..=last_y.min(count - 1) {
            for x in first_x..=last_x {
                let left = (x as f64 * TILE_SIZE - self.left).round() as i32;
                let top = (y as f64 * TILE_SIZE - self.top).round() as i32;
                tiles.push((x.rem_euclid(count) as u32, y as u32, left, top));
            }
        }
        tiles
    }
}

/// Supplies map tiles.
pub trait TileSource: Send + Sync {
    /// The 256 px tile at `zoom`/`x`/`y`, or `None` when it can't be had.
    fn tile(&self, zoom: u8, x: u32, y: u32) -> BoxFuture<'_, Option<Arc<Pixmap>>>;
}

type TileKey = (u8, u32, u32);

/// A bounded, oldest-first-evicted tile cache.
#[derive(Default)]
struct TileCache {
    tiles: HashMap<TileKey, Arc<Pixmap>>,
    order: VecDeque<TileKey>,
}

impl TileCache {
    fn get(&self, key: TileKey) -> Option<Arc<Pixmap>> {
        self.tiles.get(&key).cloned()
    }

    fn insert(&mut self, key: TileKey, tile: Arc<Pixmap>) {
        if self.tiles.insert(key, tile).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > CACHE_TILES {
            if let Some(oldest) = self.order.pop_front() {
                self.tiles.remove(&oldest);
            }
        }
    }
}

/// Tiles from a tile server's `{z}/{x}/{y}` URL template.
pub struct HttpTiles {
    template: String,
    client: reqwest::Client,
    cache: Mutex<TileCache>,
}

impl HttpTiles {
    pub fn new(template: impl Into<String>) -> Self {
        Self {
            template: template.into(),
            client: reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            cache: Mutex::default(),
        }
    }

    pub fn template(&self) -> &str {
        &self.template
    }

    async fn fetch(&self, zoom: u8, x: u32, y: u32) -> Option<Arc<Pixmap>> {
        let key = (zoom, x, y);
        if let Some(tile) = self.cache.lock().ok()?.get(key) {
            return Some(tile);
        }
        let url = self
            .template
            .replace("{z}", &zoom.to_string())
            .replace("{x}", &x.to_string())
            .replace("{y}", &y.to_string());
        let response = self.client.get(&url).send().await.ok()?;
        if !response.status().is_success() {
            tracing::debug!(status = %response.status(), "a map tile failed");
            return None;
        }
        let bytes = response.bytes().await.ok()?;
        let tile = Arc::new(Pixmap::decode_png(&bytes).ok()?);
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(key, Arc::clone(&tile));
        }
        Some(tile)
    }
}

impl TileSource for HttpTiles {
    fn tile(&self, zoom: u8, x: u32, y: u32) -> BoxFuture<'_, Option<Arc<Pixmap>>> {
        Box::pin(self.fetch(zoom, x, y))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MapError {
    #[error("there's nothing to draw on the map")]
    Empty,
    #[error("couldn't draw the map: {0}")]
    Draw(String),
}

/// The map of `snapshot` as a PNG.
pub async fn render(tiles: &dyn TileSource, snapshot: &OrderSnapshot) -> Result<Vec<u8>, MapError> {
    let pins = pins(snapshot);
    // The view fits the route as well as the pins, so a road that bends
    // outside them stays on the map.
    let points: Vec<LatLon> = pins
        .iter()
        .map(|(at, _)| *at)
        .chain(snapshot.route.iter().copied())
        .collect();
    let view = Viewport::fit(&points).ok_or(MapError::Empty)?;

    let mut image =
        Pixmap::new(WIDTH, HEIGHT).ok_or_else(|| MapError::Draw("no canvas".to_string()))?;
    let (r, g, b) = BACKGROUND;
    image.fill(Color::from_rgba8(r, g, b, 255));

    let placed = view.tiles();
    let loaded = join_all(
        placed
            .iter()
            .map(|&(x, y, _, _)| tiles.tile(view.zoom, x, y)),
    )
    .await;
    for (&(_, _, left, top), tile) in placed.iter().zip(loaded) {
        if let Some(tile) = tile {
            image.draw_pixmap(
                left,
                top,
                Pixmap::as_ref(&tile),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }

    draw_route(&mut image, &view, snapshot);
    for (at, marker) in &pins {
        draw_pin(&mut image, view.pixel(*at), *marker);
    }

    image
        .encode_png()
        .map_err(|error| MapError::Draw(error.to_string()))
}

/// The provider's road route when it sends one, otherwise a straight line
/// store → rider → home through the points that are known.
fn draw_route(image: &mut Pixmap, view: &Viewport, snapshot: &OrderSnapshot) {
    let route: Vec<LatLon> = if snapshot.route.len() >= 2 {
        snapshot.route.clone()
    } else {
        [snapshot.store, snapshot.rider_position(), snapshot.home]
            .into_iter()
            .flatten()
            .collect()
    };
    let stops: Vec<(f32, f32)> = route.into_iter().map(|at| view.pixel(at)).collect();
    if stops.len() < 2 {
        return;
    }
    let mut path = PathBuilder::new();
    path.move_to(stops[0].0, stops[0].1);
    for &(x, y) in &stops[1..] {
        path.line_to(x, y);
    }
    let Some(path) = path.finish() else {
        return;
    };
    let mut paint = Paint::default();
    let (r, g, b, a) = ROUTE;
    paint.set_color_rgba8(r, g, b, a);
    let stroke = Stroke {
        width: 4.0,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    image.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// A filled circle with a white ring.
fn draw_pin(image: &mut Pixmap, (x, y): (f32, f32), marker: Marker) {
    let mut paint = Paint::default();
    for (radius, (r, g, b)) in [(13.0, (255, 255, 255)), (10.0, marker.rgb())] {
        if let Some(circle) = PathBuilder::from_circle(x, y, radius) {
            paint.set_color_rgba8(r, g, b, 255);
            image.fill_path(
                &circle,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::modules::deliveries::model::{OrderStatus, Rider};

    const TILE_RGB: (u8, u8, u8) = (200, 220, 240);

    /// Solid tiles, counting requests.
    #[derive(Default)]
    struct FakeTiles {
        requests: AtomicUsize,
    }

    impl TileSource for FakeTiles {
        fn tile(&self, _zoom: u8, _x: u32, _y: u32) -> BoxFuture<'_, Option<Arc<Pixmap>>> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                let mut tile = Pixmap::new(256, 256)?;
                let (r, g, b) = TILE_RGB;
                tile.fill(Color::from_rgba8(r, g, b, 255));
                Some(Arc::new(tile))
            })
        }
    }

    fn snapshot() -> OrderSnapshot {
        let mut snapshot = OrderSnapshot::new(OrderStatus::PickedUp);
        snapshot.home = LatLon::new(28.40, 77.00);
        snapshot.store = LatLon::new(28.47, 77.08);
        snapshot.rider = Some(Rider {
            name: None,
            position: LatLon::new(28.46, 77.06),
        });
        snapshot
    }

    fn rgb(image: &Pixmap, (x, y): (f32, f32)) -> (u8, u8, u8) {
        let pixel = image.pixel(x as u32, y as u32).unwrap();
        (pixel.red(), pixel.green(), pixel.blue())
    }

    #[test]
    fn the_view_fits_every_pin_inside_the_padding() {
        let points: Vec<_> = pins(&snapshot()).into_iter().map(|(at, _)| at).collect();
        let view = Viewport::fit(&points).unwrap();
        for at in points {
            let (x, y) = view.pixel(at);
            assert!((PADDING as f32 - 1.0..=WIDTH as f32 - PADDING as f32 + 1.0).contains(&x));
            assert!((PADDING as f32 - 1.0..=HEIGHT as f32 - PADDING as f32 + 1.0).contains(&y));
        }
        // A lone pin sits in the middle at the closest zoom.
        let lone = Viewport::fit(&[LatLon::new(28.4, 77.0).unwrap()]).unwrap();
        assert_eq!(lone.zoom, MAX_ZOOM);
        let (x, y) = lone.pixel(LatLon::new(28.4, 77.0).unwrap());
        assert!((x - WIDTH as f32 / 2.0).abs() < 1.0 && (y - HEIGHT as f32 / 2.0).abs() < 1.0);
        assert!(Viewport::fit(&[]).is_none());
    }

    #[test]
    fn the_tiles_cover_the_image() {
        let view = Viewport::fit(&[LatLon::new(28.4, 77.0).unwrap()]).unwrap();
        let tiles = view.tiles();
        // 640×400 spans 3–4 tiles across and 2–3 down.
        assert!((6..=12).contains(&tiles.len()), "{}", tiles.len());
        for &(_, _, left, top) in &tiles {
            assert!(left >= -256 && left < WIDTH as i32, "{left}");
            assert!(top >= -256 && top < HEIGHT as i32, "{top}");
        }
    }

    #[tokio::test]
    async fn the_map_draws_tiles_and_pins() {
        let tiles = FakeTiles::default();
        let snapshot = snapshot();
        let png = render(&tiles, &snapshot).await.unwrap();
        let image = Pixmap::decode_png(&png).unwrap();
        assert_eq!((image.width(), image.height()), (WIDTH, HEIGHT));
        assert!(tiles.requests.load(Ordering::Relaxed) > 0);

        let points: Vec<_> = pins(&snapshot).into_iter().map(|(at, _)| at).collect();
        let view = Viewport::fit(&points).unwrap();
        let rider = view.pixel(snapshot.rider_position().unwrap());
        assert_eq!(rgb(&image, rider), Marker::Rider.rgb());
        assert_eq!(
            rgb(&image, view.pixel(snapshot.home.unwrap())),
            Marker::Home.rgb()
        );
        // A corner, away from the pins, shows the tile.
        assert_eq!(rgb(&image, (2.0, 2.0)), TILE_RGB);
    }

    #[tokio::test]
    async fn a_route_is_drawn_and_kept_in_view() {
        let tiles = FakeTiles::default();
        let mut snapshot = OrderSnapshot::new(OrderStatus::PickedUp);
        snapshot.store = LatLon::new(28.45, 77.08);
        snapshot.home = LatLon::new(28.47, 77.09);
        // A road that bends well east of both pins.
        let bend = LatLon::new(28.46, 77.12).unwrap();
        snapshot.route = vec![snapshot.store.unwrap(), bend, snapshot.home.unwrap()];

        let png = render(&tiles, &snapshot).await.unwrap();
        let image = Pixmap::decode_png(&png).unwrap();
        let points = [snapshot.store.unwrap(), bend, snapshot.home.unwrap()];
        let view = Viewport::fit(&points).unwrap();
        let (x, y) = view.pixel(bend);
        assert!((0.0..WIDTH as f32).contains(&x) && (0.0..HEIGHT as f32).contains(&y));
        // The bend is on the drawn line, not left as bare tile.
        assert_ne!(rgb(&image, (x, y)), TILE_RGB);
    }

    #[tokio::test]
    async fn an_order_without_positions_has_no_map() {
        let tiles = FakeTiles::default();
        let empty = OrderSnapshot::new(OrderStatus::Placed);
        assert!(matches!(render(&tiles, &empty).await, Err(MapError::Empty)));
    }

    #[test]
    fn the_cache_evicts_the_oldest_tile() {
        let mut cache = TileCache::default();
        let tile = Arc::new(Pixmap::new(1, 1).unwrap());
        for x in 0..=CACHE_TILES as u32 {
            cache.insert((1, x, 0), Arc::clone(&tile));
        }
        assert!(cache.get((1, 0, 0)).is_none());
        assert!(cache.get((1, CACHE_TILES as u32, 0)).is_some());
        assert_eq!(cache.tiles.len(), CACHE_TILES);
    }
}
