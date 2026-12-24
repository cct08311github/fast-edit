//! Icons as strokes and circles on a 16 by 16 grid, so no icon font is needed.

/// Side of the square an icon is drawn in.
pub const SIZE: f32 = 16.0;
/// Width of an icon's strokes, drawn with round ends.
pub const STROKE: f32 = 1.5;

/// The icons widgets and callers can show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(missing_docs)]
#[non_exhaustive]
pub enum Icon {
    Search,
    File,
    Folder,
    Person,
    Plus,
    Close,
    Info,
    Warning,
    Error,
    /// A bin, for what deletes.
    Trash,
}

/// An outline of a circle: the middle and the radius.
type Circle = (f32, f32, f32);

const RING: &[Circle] = &[(8.0, 8.0, 6.5)];

impl Icon {
    /// Every icon.
    pub const ALL: [Icon; 10] = [
        Icon::Search,
        Icon::File,
        Icon::Folder,
        Icon::Person,
        Icon::Plus,
        Icon::Close,
        Icon::Info,
        Icon::Warning,
        Icon::Error,
        Icon::Trash,
    ];

    /// The circles of the icon, each as middle x, middle y and radius.
    pub fn circles(self) -> &'static [(f32, f32, f32)] {
        match self {
            Icon::Search => &[(7.0, 7.0, 5.0)],
            Icon::Person => &[(8.0, 5.0, 3.0)],
            Icon::Info | Icon::Error => RING,
            _ => &[],
        }
    }

    /// The strokes that make the icon; a closed outline repeats its first point.
    pub fn strokes(self) -> &'static [&'static [(f32, f32)]] {
        match self {
            Icon::Search => &[&[(10.6, 10.6), (14.0, 14.0)]],
            Icon::File => &[
                &[(3.5, 1.5), (9.5, 1.5), (12.5, 4.5), (12.5, 14.5), (3.5, 14.5), (3.5, 1.5)],
                &[(9.5, 1.5), (9.5, 4.5), (12.5, 4.5)],
            ],
            Icon::Folder => {
                &[&[(1.5, 3.5), (6.0, 3.5), (7.5, 5.5), (14.5, 5.5), (14.5, 13.0), (1.5, 13.0), (1.5, 3.5)]]
            }
            Icon::Person => &[&[(2.5, 14.0), (3.5, 11.5), (6.0, 10.5), (10.0, 10.5), (12.5, 11.5), (13.5, 14.0)]],
            Icon::Plus => &[&[(8.0, 3.0), (8.0, 13.0)], &[(3.0, 8.0), (13.0, 8.0)]],
            Icon::Close => &[&[(4.0, 4.0), (12.0, 12.0)], &[(12.0, 4.0), (4.0, 12.0)]],
            Icon::Info => &[&[(8.0, 7.5), (8.0, 11.0)], &[(8.0, 4.8), (8.0, 5.0)]],
            Icon::Warning => &[
                &[(8.0, 1.5), (15.0, 14.0), (1.0, 14.0), (8.0, 1.5)],
                &[(8.0, 6.0), (8.0, 9.5)],
                &[(8.0, 11.6), (8.0, 11.8)],
            ],
            Icon::Error => &[&[(5.5, 5.5), (10.5, 10.5)], &[(10.5, 5.5), (5.5, 10.5)]],
            Icon::Trash => &[
                &[(2.5, 4.0), (13.5, 4.0)],
                &[(6.0, 4.0), (6.0, 2.0), (10.0, 2.0), (10.0, 4.0)],
                &[(4.0, 4.0), (4.8, 14.0), (11.2, 14.0), (12.0, 4.0)],
                &[(6.6, 6.5), (6.8, 11.5)],
                &[(9.4, 6.5), (9.2, 11.5)],
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_stays_on_the_grid() {
        for icon in Icon::ALL {
            assert!(!icon.strokes().is_empty());
            for stroke in icon.strokes() {
                assert!(stroke.len() >= 2, "{icon:?}");
                assert!(stroke.iter().all(|p| (0.0..=SIZE).contains(&p.0) && (0.0..=SIZE).contains(&p.1)), "{icon:?}");
            }
            assert!(icon.circles().iter().all(|c| c.0 - c.2 >= 0.0 && c.0 + c.2 <= SIZE && c.1 - c.2 >= 0.0));
        }
    }

    #[test]
    fn round_icons_are_circles() {
        for icon in [Icon::Search, Icon::Info, Icon::Error] {
            assert_eq!(icon.circles().len(), 1, "{icon:?}");
        }
    }
}
