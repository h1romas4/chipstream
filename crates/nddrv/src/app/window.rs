use std::time::Duration;

use gpui_kit::*;

#[cfg(target_os = "macos")]
use super::APP_TITLE;
use crate::library::WindowSettings;

const INITIAL_WINDOW_SIZE: Size<Pixels> = size(px(1600.), px(900.));

#[cfg(target_os = "macos")]
actions!(nddrv, [Quit]);

#[cfg(target_os = "macos")]
pub(super) fn configure_app_menu(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus([Menu::new(APP_TITLE).items([MenuItem::action("Quit NDDRV", Quit)])]);
}

fn initial_window_bounds(visible: Bounds<Pixels>, requested: Size<Pixels>) -> Bounds<Pixels> {
    let window_size = requested.min(&visible.size);
    let origin = point(
        visible.origin.x + (visible.size.width - window_size.width) / 2.,
        visible.origin.y + (visible.size.height - window_size.height) / 2.,
    );
    Bounds::new(origin, window_size)
}

pub(super) fn restored_window_bounds(
    visible: Option<Bounds<Pixels>>,
    settings: Option<WindowSettings>,
) -> WindowBounds {
    let requested = settings.map_or(INITIAL_WINDOW_SIZE, |settings| {
        size(px(settings.width), px(settings.height))
    });
    let bounds = visible.map_or_else(
        || Bounds::new(point(px(0.), px(0.)), requested),
        |visible| initial_window_bounds(visible, requested),
    );
    if settings.is_some_and(|settings| settings.maximized) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

pub(super) fn update_window_settings(settings: &mut WindowSettings, bounds: WindowBounds) -> bool {
    let previous = *settings;
    match bounds {
        WindowBounds::Windowed(bounds) => {
            let width = bounds.size.width.as_f32();
            let height = bounds.size.height.as_f32();
            if !width.is_finite()
                || !height.is_finite()
                || !(1.0..=65_536.0).contains(&width)
                || !(1.0..=65_536.0).contains(&height)
            {
                return false;
            }
            settings.width = width;
            settings.height = height;
            settings.maximized = false;
        }
        WindowBounds::Maximized(_) => settings.maximized = true,
        WindowBounds::Fullscreen(_) => return false,
    }
    *settings != previous
}

pub(super) fn window_observation_ready(
    visible: bool,
    elapsed: Option<Duration>,
    maximized_changed: bool,
) -> bool {
    visible
        && match elapsed {
            Some(elapsed) => elapsed >= Duration::from_millis(100),
            None => maximized_changed,
        }
}

#[cfg(test)]
mod tests {
    use super::{initial_window_bounds, restored_window_bounds, update_window_settings};

    #[test]
    fn initial_window_fits_and_centers_in_visible_area() {
        use crate::library::WindowSettings;
        use gpui_kit::{Bounds, WindowBounds, point, px, size};

        let visible = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1040.)));
        let bounds = initial_window_bounds(visible, size(px(1600.), px(900.)));
        assert_eq!(bounds.size, size(px(1600.), px(900.)));
        assert_eq!(bounds.origin, point(px(160.), px(70.)));

        let visible = Bounds::new(point(px(10.), px(20.)), size(px(1100.), px(680.)));
        let bounds = initial_window_bounds(visible, size(px(1600.), px(900.)));
        assert_eq!(bounds, visible);
        let settings = WindowSettings {
            width: 1400.,
            height: 800.,
            maximized: true,
        };
        assert_eq!(
            restored_window_bounds(Some(visible), Some(settings)),
            WindowBounds::Maximized(visible)
        );
        assert_eq!(
            restored_window_bounds(
                Some(visible),
                Some(WindowSettings {
                    width: 600.,
                    height: 400.,
                    maximized: false,
                })
            ),
            WindowBounds::Windowed(Bounds::new(
                point(px(260.), px(160.)),
                size(px(600.), px(400.))
            ))
        );
    }

    #[test]
    fn restored_window_keeps_saved_size_without_primary_display() {
        use crate::library::{self, Config, WindowSettings};
        use gpui_kit::{Bounds, WindowBounds, point, px, size};

        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(2200.), px(1200.)));
        let mut settings = WindowSettings {
            width: 2200.,
            height: 1200.,
            maximized: false,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        library::save_config(
            &path,
            &Config {
                window: Some(settings),
                ..Config::default()
            },
        )
        .unwrap();
        let loaded = library::load_config(&path).unwrap();
        assert_eq!(
            restored_window_bounds(None, loaded.window),
            WindowBounds::Windowed(bounds)
        );
        settings.maximized = true;
        assert_eq!(
            restored_window_bounds(None, Some(settings)),
            WindowBounds::Maximized(bounds)
        );
        assert_eq!(
            restored_window_bounds(None, None),
            WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(1600.), px(900.))
            ))
        );
    }

    #[test]
    fn window_settings_preserve_normal_size_across_maximization() {
        use crate::library::WindowSettings;
        use gpui_kit::{Bounds, WindowBounds, point, px, size};

        let mut settings = WindowSettings {
            width: 800.,
            height: 600.,
            maximized: false,
        };
        let bounds =
            |width, height| Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
        assert!(update_window_settings(
            &mut settings,
            WindowBounds::Windowed(bounds(1200., 700.))
        ));
        assert!(update_window_settings(
            &mut settings,
            WindowBounds::Maximized(bounds(1920., 1080.))
        ));
        assert_eq!(
            settings,
            WindowSettings {
                width: 1200.,
                height: 700.,
                maximized: true,
            }
        );
        assert!(!update_window_settings(
            &mut settings,
            WindowBounds::Fullscreen(bounds(1920., 1080.))
        ));
        assert!(!update_window_settings(
            &mut settings,
            WindowBounds::Windowed(bounds(0., 0.))
        ));
        assert!(update_window_settings(
            &mut settings,
            WindowBounds::Windowed(bounds(1000., 650.))
        ));
        assert_eq!(
            settings,
            WindowSettings {
                width: 1000.,
                height: 650.,
                maximized: false,
            }
        );
    }

    #[test]
    fn window_observation_waits_for_bounds_and_state_to_settle() {
        use super::window_observation_ready;
        use std::time::Duration;

        assert!(!window_observation_ready(
            true,
            Some(Duration::from_millis(99)),
            true
        ));
        assert!(window_observation_ready(
            true,
            Some(Duration::from_millis(100)),
            true
        ));
        assert!(!window_observation_ready(
            false,
            Some(Duration::from_secs(1)),
            true
        ));
        assert!(window_observation_ready(true, None, true));
        assert!(!window_observation_ready(true, None, false));
    }
}
