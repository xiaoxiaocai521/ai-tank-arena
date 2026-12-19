//! 难度档位与地图定义。

use crate::rng::Rng;
use serde::{Deserialize, Serialize};

/// 单个网格边长（像素）。
pub const CELL: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Difficulty {
    Easy,
    Normal,
    Hard,
    Hell,
}

impl Difficulty {
    pub fn all() -> [Difficulty; 4] {
        [
            Difficulty::Easy,
            Difficulty::Normal,
            Difficulty::Hard,
            Difficulty::Hell,
        ]
    }

    pub fn spec(self) -> DifficultySpec {
        match self {
            Difficulty::Easy => DifficultySpec {
                label: "简单",
                cols: 35,
                rows: 23,
                wall_density: 0.08,
                bullet_speed: 6.0,
                tank_speed: 3.0,
            },
            Difficulty::Normal => DifficultySpec {
                label: "普通",
                cols: 45,
                rows: 29,
                wall_density: 0.12,
                bullet_speed: 8.0,
                tank_speed: 3.2,
            },
            Difficulty::Hard => DifficultySpec {
                label: "困难",
                cols: 60,
                rows: 38,
                wall_density: 0.16,
                bullet_speed: 10.0,
                tank_speed: 3.5,
            },
            Difficulty::Hell => DifficultySpec {
                label: "地狱",
                cols: 80,
                rows: 50,
                wall_density: 0.20,
                bullet_speed: 12.0,
                tank_speed: 3.8,
            },
        }
    }

    pub fn parse(s: &str) -> Option<Difficulty> {
        match s.to_ascii_lowercase().as_str() {
            "easy" | "简单" => Some(Difficulty::Easy),
            "normal" | "普通" => Some(Difficulty::Normal),
            "hard" | "困难" => Some(Difficulty::Hard),
            "hell" | "地狱" => Some(Difficulty::Hell),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DifficultySpec {
    pub label: &'static str,
    pub cols: usize,
    pub rows: usize,
    /// 内部格子的墙体覆盖率目标。
    pub wall_density: f32,
    /// 子弹速度（像素/tick）。
    pub bullet_speed: f32,
    pub tank_speed: f32,
}

/// 渲染与脚本可见的墙体矩形（像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WallRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameMap {
    pub seed: u64,
    pub difficulty: Difficulty,
    pub cols: usize,
    pub rows: usize,
    pub cell: f32,
    pub width: f32,
    pub height: f32,
    /// 行优先，true = 墙。
    #[serde(skip)]
    grid: Vec<bool>,
    /// 合并后的墙体矩形，供渲染与脚本使用。
    pub walls: Vec<WallRect>,
    /// 出生点（像素），按对称配对排列。
    pub spawns: Vec<(f32, f32)>,
}

impl GameMap {
    pub fn generate(seed: u64, difficulty: Difficulty) -> GameMap {
        let spec = difficulty.spec();
        for attempt in 0..80u64 {
            let mut rng = Rng::new(seed.wrapping_add(attempt * 7919));
            if let Some(map) = Self::try_generate(seed, difficulty, &spec, &mut rng) {
                return map;
            }
        }
        // 兜底：空旷场地（只有外框），保证一定能开局。
        Self::try_generate(seed, difficulty, &spec, &mut Rng::new(1))
            .unwrap_or_else(|| Self::empty(seed, difficulty))
    }

    fn empty(seed: u64, difficulty: Difficulty) -> GameMap {
        let spec = difficulty.spec();
        let grid = vec![false; spec.cols * spec.rows];
        let mut map = GameMap {
            seed,
            difficulty,
            cols: spec.cols,
            rows: spec.rows,
            cell: CELL,
            width: spec.cols as f32 * CELL,
            height: spec.rows as f32 * CELL,
            grid,
            walls: Vec::new(),
            spawns: Vec::new(),
        };
        map.spawns = map.default_spawns();
        map.walls = map.build_rects();
        map
    }

    fn try_generate(
        seed: u64,
        difficulty: Difficulty,
        spec: &DifficultySpec,
        rng: &mut Rng,
    ) -> Option<GameMap> {
        let cols = spec.cols;
        let rows = spec.rows;
        let mut grid = vec![false; cols * rows];

        // 外框
        for x in 0..cols {
            grid[x] = true;
            grid[(rows - 1) * cols + x] = true;
        }
        for y in 0..rows {
            grid[y * cols] = true;
            grid[y * cols + cols - 1] = true;
        }

        // 先在左半区撒墙，再 180° 旋转镜像，保证双方公平。
        let half = cols / 2;
        let interior = (half.saturating_sub(1)) * (rows.saturating_sub(2));
        let target = ((interior as f32) * spec.wall_density) as usize;
        let mut placed = 0usize;
        let mut guard = 0usize;
        while placed < target && guard < 4000 {
            guard += 1;
            let horizontal = rng.next_bool();
            let len: usize = if horizontal {
                rng.range_inclusive(2, 6)
            } else {
                rng.range_inclusive(2, 5)
            };
            let x0 = rng.range(1, half.max(2));
            let y0 = rng.range(1, rows.saturating_sub(1).max(2));
            let mut cells = Vec::with_capacity(len);
            for i in 0..len {
                let (cx, cy) = if horizontal { (x0 + i, y0) } else { (x0, y0 + i) };
                if cx == 0 || cx >= cols - 1 || cy == 0 || cy >= rows - 1 {
                    break;
                }
                cells.push((cx, cy));
            }
            if cells.len() < 2 {
                continue;
            }
            // 不允许贴边成墙皮，也不允许重叠。
            if cells.iter().any(|&(cx, cy)| grid[cy * cols + cx]) {
                continue;
            }
            for &(cx, cy) in &cells {
                grid[cy * cols + cx] = true;
            }
            for &(cx, cy) in &cells {
                let mx = cols - 1 - cx;
                let my = rows - 1 - cy;
                grid[my * cols + mx] = true;
            }
            placed += cells.len() * 2;
        }

        let mut map = GameMap {
            seed,
            difficulty,
            cols,
            rows,
            cell: CELL,
            width: cols as f32 * CELL,
            height: rows as f32 * CELL,
            grid,
            walls: Vec::new(),
            spawns: Vec::new(),
        };

        map.spawns = map.pick_spawns(rng)?;
        if !map.connectivity_ok() {
            return None;
        }
        map.walls = map.build_rects();
        Some(map)
    }

    /// 在左半区挑 5 个出生格，镜像出 10 个点。
    fn pick_spawns(&self, rng: &mut Rng) -> Option<Vec<(f32, f32)>> {
        let cols = self.cols;
        let rows = self.rows;
        let half = cols / 2;
        let mut candidates: Vec<(usize, usize)> = Vec::new();
        for y in 2..rows.saturating_sub(2) {
            for x in 2..half.saturating_sub(1) {
                if self.free_around(x, y) {
                    candidates.push((x, y));
                }
            }
        }
        if candidates.len() < 5 {
            return None;
        }
        // 洗牌
        for i in (1..candidates.len()).rev() {
            let j = rng.range(0, i + 1);
            candidates.swap(i, j);
        }
        let min_dist = ((rows.min(cols) as f32) * 0.28).max(6.0);
        let mut chosen: Vec<(usize, usize)> = Vec::new();
        for (x, y) in candidates {
            if chosen
                .iter()
                .all(|&(cx, cy)| dist_cells((x, y), (cx, cy)) >= min_dist)
            {
                chosen.push((x, y));
                if chosen.len() == 5 {
                    break;
                }
            }
        }
        if chosen.len() < 5 {
            return None;
        }
        let mut spawns = Vec::with_capacity(10);
        for &(x, y) in &chosen {
            spawns.push(cell_center(x, y));
        }
        for &(x, y) in &chosen {
            spawns.push(cell_center(cols - 1 - x, rows - 1 - y));
        }
        Some(spawns)
    }

    fn default_spawns(&self) -> Vec<(f32, f32)> {
        let cols = self.cols;
        let rows = self.rows;
        let pts = [
            (2, 2),
            (cols / 4, rows / 2),
            (2, rows - 3),
            (cols / 2 - 3, rows / 4),
            (cols / 2 - 3, rows - 1 - rows / 4),
        ];
        let mut spawns = Vec::with_capacity(10);
        for &(x, y) in &pts {
            spawns.push(cell_center(x, y));
        }
        for &(x, y) in &pts {
            spawns.push(cell_center(cols - 1 - x, rows - 1 - y));
        }
        spawns
    }

    /// 出生格周围 3x3 必须为空，避免卡墙。
    fn free_around(&self, cx: usize, cy: usize) -> bool {
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let x = cx as i32 + dx;
                let y = cy as i32 + dy;
                if self.is_wall_cell(x, y) {
                    return false;
                }
            }
        }
        true
    }

    /// flood fill：所有出生点必须互相连通，且可达空地占比足够。
    fn connectivity_ok(&self) -> bool {
        let cols = self.cols;
        let rows = self.rows;
        let total_free = self.grid.iter().filter(|&&w| !w).count();
        if total_free == 0 {
            return false;
        }
        let start = match self.spawns.first() {
            Some(&(sx, sy)) => (
                (sx / self.cell) as usize,
                (sy / self.cell) as usize,
            ),
            None => return false,
        };
        let mut seen = vec![false; cols * rows];
        let mut stack = vec![start];
        let mut reached = 0usize;
        seen[start.1 * cols + start.0] = true;
        while let Some((x, y)) = stack.pop() {
            reached += 1;
            let mut push = |nx: i32, ny: i32, stack: &mut Vec<(usize, usize)>, seen: &mut Vec<bool>| {
                if nx < 0 || ny < 0 || nx as usize >= cols || ny as usize >= rows {
                    return;
                }
                let (ux, uy) = (nx as usize, ny as usize);
                let idx = uy * cols + ux;
                if self.grid[idx] || seen[idx] {
                    return;
                }
                seen[idx] = true;
                stack.push((ux, uy));
            };
            push(x as i32 + 1, y as i32, &mut stack, &mut seen);
            push(x as i32 - 1, y as i32, &mut stack, &mut seen);
            push(x as i32, y as i32 + 1, &mut stack, &mut seen);
            push(x as i32, y as i32 - 1, &mut stack, &mut seen);
        }
        if (reached as f32) / (total_free as f32) < 0.9 {
            return false;
        }
        self.spawns.iter().all(|&(sx, sy)| {
            let cx = (sx / self.cell) as usize;
            let cy = (sy / self.cell) as usize;
            seen.get(cy * cols + cx).copied().unwrap_or(false)
        })
    }

    /// 把网格合并成矩形：先向右延伸，再向下延伸。
    fn build_rects(&self) -> Vec<WallRect> {
        let cols = self.cols;
        let rows = self.rows;
        let mut used = vec![false; cols * rows];
        let mut rects = Vec::new();
        for y in 0..rows {
            for x in 0..cols {
                let idx = y * cols + x;
                if !self.grid[idx] || used[idx] {
                    continue;
                }
                let mut w = 1;
                while x + w < cols && self.grid[y * cols + x + w] && !used[y * cols + x + w] {
                    w += 1;
                }
                let mut h = 1;
                'outer: while y + h < rows {
                    for k in 0..w {
                        let i = (y + h) * cols + x + k;
                        if !self.grid[i] || used[i] {
                            break 'outer;
                        }
                    }
                    h += 1;
                }
                for dy in 0..h {
                    for dx in 0..w {
                        used[(y + dy) * cols + x + dx] = true;
                    }
                }
                rects.push(WallRect {
                    x: x as f32 * self.cell,
                    y: y as f32 * self.cell,
                    w: w as f32 * self.cell,
                    h: h as f32 * self.cell,
                });
            }
        }
        rects
    }

    pub fn is_wall_cell(&self, cx: i32, cy: i32) -> bool {
        if cx < 0 || cy < 0 || cx as usize >= self.cols || cy as usize >= self.rows {
            return true;
        }
        self.grid[cy as usize * self.cols + cx as usize]
    }

    /// 圆是否与墙体或边界相交。
    pub fn circle_hits_wall(&self, x: f32, y: f32, r: f32) -> bool {
        if x - r < 0.0 || y - r < 0.0 || x + r > self.width || y + r > self.height {
            return true;
        }
        let c0x = ((x - r) / self.cell).floor() as i32;
        let c1x = ((x + r) / self.cell).floor() as i32;
        let c0y = ((y - r) / self.cell).floor() as i32;
        let c1y = ((y + r) / self.cell).floor() as i32;
        for cy in c0y..=c1y {
            for cx in c0x..=c1x {
                if !self.is_wall_cell(cx, cy) {
                    continue;
                }
                let rx = cx as f32 * self.cell;
                let ry = cy as f32 * self.cell;
                let nearest_x = x.clamp(rx, rx + self.cell);
                let nearest_y = y.clamp(ry, ry + self.cell);
                let dx = x - nearest_x;
                let dy = y - nearest_y;
                if dx * dx + dy * dy < r * r {
                    return true;
                }
            }
        }
        false
    }

    /// 子弹是否撞墙。
    pub fn point_hits_wall(&self, x: f32, y: f32) -> bool {
        if x < 0.0 || y < 0.0 || x >= self.width || y >= self.height {
            return true;
        }
        self.is_wall_cell((x / self.cell) as i32, (y / self.cell) as i32)
    }
}

fn cell_center(cx: usize, cy: usize) -> (f32, f32) {
    ((cx as f32 + 0.5) * CELL, (cy as f32 + 0.5) * CELL)
}

fn dist_cells(a: (usize, usize), b: (usize, usize)) -> f32 {
    let dx = a.0 as f32 - b.0 as f32;
    let dy = a.1 as f32 - b.1 as f32;
    (dx * dx + dy * dy).sqrt()
}
