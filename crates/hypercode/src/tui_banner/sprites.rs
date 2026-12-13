pub(crate) const SPECULAR: (u8, u8, u8) = (167, 139, 250);
pub(crate) const BRAND: (u8, u8, u8) = (107, 54, 176);
pub(crate) const DEEP: (u8, u8, u8) = (73, 37, 123);
pub(crate) const GOLD: (u8, u8, u8) = (248, 208, 44);
pub(crate) const SPARK: (u8, u8, u8) = (255, 243, 176);
pub(crate) const SLATE: (u8, u8, u8) = (148, 163, 184);

pub(crate) const HERO_REST: [&str; 12] = [
    ".....PPPPPP.....",
    "...PPLPDDDDPP...",
    "..PPPLDDDDDDPP..",
    "..PDDDDDDDDDDP..",
    "..DDPDDDDDDPDD..",
    "....GGGGGGGG....",
    ".G..G.GG.G..G.G.",
    ".G.GGGG..GGGG.G.",
    "...G..G..G..G...",
    "....GG....GG....",
    ".....G....G.....",
    "................",
];

pub(crate) const MED_REST: [&str; 6] = [
    "..PPLPPP..",
    ".PDDDDDDP.",
    ".DPPPPPPD.",
    "..GGGGGG..",
    ".G.G..G.G.",
    "..G....G..",
];

pub(crate) const WORDMARK_HYPER: [&str; 4] = [
    "█  █ █  █ █▀▀█ █▀▀▀ █▀▀█",
    "█▀▀█ ▀▄▄▀ █▄▄█ █▀▀  █▄▄▀",
    "█  █  ██  █    █    █ ▀▄",
    "▀  ▀  ▀▀  ▀    ▀▀▀▀ ▀  ▀",
];

pub(crate) const WORDMARK_CODE: [&str; 4] = [
    "█▀▀▀ █▀▀█ █▀▀▄ █▀▀▀",
    "█    █  █ █  █ █▀▀ ",
    "█    █  █ █  █ █   ",
    "▀▀▀▀ ▀▀▀▀ ▀▀▀  ▀▀▀▀",
];

fn pixel_color(
    ch: char,
    y: usize,
    spark_row: Option<usize>,
    dome_scale: f32,
) -> Option<(u8, u8, u8)> {
    let scale = dome_scale.clamp(0.0, 1.0);
    match ch {
        'P' => Some((
            (BRAND.0 as f32 * scale) as u8,
            (BRAND.1 as f32 * scale) as u8,
            (BRAND.2 as f32 * scale) as u8,
        )),
        'L' => Some((
            (SPECULAR.0 as f32 * scale) as u8,
            (SPECULAR.1 as f32 * scale) as u8,
            (SPECULAR.2 as f32 * scale) as u8,
        )),
        'D' => Some((
            (DEEP.0 as f32 * scale) as u8,
            (DEEP.1 as f32 * scale) as u8,
            (DEEP.2 as f32 * scale) as u8,
        )),
        'G' if spark_row == Some(y) => Some(SPARK),
        'G' => Some(GOLD),
        _ => None,
    }
}

pub(crate) fn render_halfblock_rows(
    grid: &[&str],
    dome_end_row: usize,
    dome_scale: f32,
    max_tentacle_row: usize,
    spark_row: Option<usize>,
) -> Vec<String> {
    let mut rows = Vec::new();
    for y in (0..grid.len()).step_by(2) {
        let top = grid[y];
        let bot = if y + 1 < grid.len() { grid[y + 1] } else { "" };
        let mut row = String::new();
        for x in 0..top.len() {
            let top_ch = top.chars().nth(x).unwrap_or(' ');
            let bot_ch = bot.chars().nth(x).unwrap_or(' ');
            let top_visible = y < dome_end_row || y <= max_tentacle_row;
            let bot_visible = y + 1 < dome_end_row || y < max_tentacle_row;
            let top_color = if top_visible {
                pixel_color(top_ch, y, spark_row, dome_scale)
            } else {
                None
            };
            let bot_color = if bot_visible {
                pixel_color(bot_ch, y + 1, spark_row, dome_scale)
            } else {
                None
            };
            match (top_color, bot_color) {
                (Some(tc), Some(bc)) => {
                    row.push_str(&format!(
                        "\x1b[38;2;{};{};{};48;2;{};{};{}m▀",
                        tc.0, tc.1, tc.2, bc.0, bc.1, bc.2
                    ));
                }
                (Some(tc), None) => {
                    row.push_str(&format!("\x1b[0;38;2;{};{};{}m▀", tc.0, tc.1, tc.2));
                }
                (None, Some(bc)) => {
                    row.push_str(&format!("\x1b[0;38;2;{};{};{}m▄", bc.0, bc.1, bc.2));
                }
                (None, None) => {
                    row.push_str("\x1b[0m ");
                }
            }
        }
        row.push_str("\x1b[0m");
        rows.push(row);
    }
    rows
}

pub(crate) fn render_swimming_halfblock_rows(
    base: &[&str],
    dome_end_row: usize,
    dome_scale: f32,
    max_tentacle_row: usize,
    spark_row: Option<usize>,
    swim_phase: f32,
    swim_amp: f32,
) -> Vec<String> {
    if swim_amp <= 0.001 {
        return render_halfblock_rows(base, dome_end_row, dome_scale, max_tentacle_row, spark_row);
    }

    let height = base.len();
    let width = base[0].len();

    // Build canvas
    let mut canvas: Vec<Vec<char>> = vec![vec!['.'; width]; height];

    let cx = (width as f32 - 1.0) / 2.0;
    let pulse = swim_phase.sin() * swim_amp;

    // Dome rows: squash/stretch
    for y in 0..dome_end_row {
        let row = base[y];
        for x in 0..width {
            let ch = row.chars().nth(x).unwrap_or('.');
            if ch == '.' {
                continue;
            }
            let nx = (x as f32 + (x as f32 - cx) * (-0.12 * pulse))
                .round()
                .clamp(0.0, (width - 1) as f32) as usize;
            canvas[y][nx] = ch;
        }
        // Fill 1-pixel holes
        for x in 1..width - 1 {
            if canvas[y][x] == '.' && canvas[y][x - 1] != '.' && canvas[y][x + 1] != '.' {
                canvas[y][x] = canvas[y][x - 1];
            }
        }
    }

    // Tentacle rows: sway + flare
    for y in dome_end_row..=max_tentacle_row {
        if y >= height {
            break;
        }
        let row = base[y];
        let depth = (y - dome_end_row) as f32;
        let row_phase = swim_phase - 0.65 * (depth + 1.0);
        let sway = row_phase.sin() * (0.45 + 0.30 * depth) * swim_amp;
        for x in 0..width {
            let ch = row.chars().nth(x).unwrap_or('.');
            if ch == '.' {
                continue;
            }
            let side = if (x as f32) < cx { -1.0 } else { 1.0 };
            let flare = (swim_phase - 0.55 * depth).cos() * 0.20 * swim_amp * side;
            let nx = (x as f32 + sway + flare)
                .round()
                .clamp(0.0, (width - 1) as f32) as usize;
            canvas[y][nx] = ch;
        }
    }

    // Convert canvas to strings
    let owned: Vec<String> = canvas
        .into_iter()
        .map(|r| r.into_iter().collect())
        .collect();
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();

    render_halfblock_rows(&refs, dome_end_row, dome_scale, max_tentacle_row, spark_row)
}
