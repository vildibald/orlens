//! Icons beyond gpui-component's default set: only the listed Lucide SVGs
//! are embedded, everything else falls back to the default bundle.

use std::borrow::Cow;

use gpui_kit::assets::Assets;
use gpui_kit::*;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Boxes,
        CircleQuestionMark,
        Container,
        Funnel,
        Lock,
        ScrollText,
        SquarePen,
        SquareTerminal,
        Tags,
        Trash
    ]
);

/// The default component icons plus [`ExtraIcons`].
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
