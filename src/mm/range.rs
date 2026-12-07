//! Полуинтервалы [start, end) и вычитание диапазонов.
#![allow(dead_code)]
use crate::config::PAGE_SIZE;

#[derive(Clone, Copy, Default, Debug)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

impl Range {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

pub fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}
pub fn align_down(v: usize, a: usize) -> usize {
    v & !(a - 1)
}

/// Добавить диапазон; false, если список полон.
pub fn push(list: &mut [Range], n: &mut usize, r: Range) -> bool {
    if r.end <= r.start {
        return true;
    }
    if *n >= list.len() {
        return false;
    }
    list[*n] = r;
    *n += 1;
    true
}

/// Вычесть [ex_start, ex_end) из списка. Возвращает true при нехватке места
/// (в этом случае часть остатка потеряна — безопасная сторона для PMM).
pub fn exclude(list: &mut [Range], n: &mut usize, ex_start: usize, ex_end: usize) -> bool {
    let mut overflow = false;
    let mut i = 0;
    while i < *n {
        let r = list[i];
        if ex_end <= r.start || ex_start >= r.end {
            i += 1;
            continue;
        }
        let left = r.start < ex_start;
        let right = r.end > ex_end;
        match (left, right) {
            (false, false) => {
                list[i] = list[*n - 1];
                *n -= 1;
            }
            (true, false) => {
                list[i].end = ex_start;
                i += 1;
            }
            (false, true) => {
                list[i].start = ex_end;
                i += 1;
            }
            (true, true) => {
                list[i].end = ex_start;
                if *n < list.len() {
                    list[*n] = Range { start: ex_end, end: r.end };
                    *n += 1;
                } else {
                    overflow = true;
                }
                i += 1;
            }
        }
    }
    overflow
}

pub fn sort(list: &mut [Range]) {
    for i in 1..list.len() {
        let mut j = i;
        while j > 0 && list[j - 1].start > list[j].start {
            list.swap(j - 1, j);
            j -= 1;
        }
    }
}

/// Слить перекрывающиеся/смежные диапазоны. Возвращает новый размер.
/// Нужен для DTB, где `/memory` может быть описан несколькими узлами.
pub fn merge(list: &mut [Range], n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    sort(&mut list[..n]);
    let mut out = 1;
    for i in 1..n {
        let r = list[i];
        if r.start <= list[out - 1].end {
            if r.end > list[out - 1].end {
                list[out - 1].end = r.end;
            }
        } else {
            list[out] = r;
            out += 1;
        }
    }
    out
}

pub fn page_align_inward(r: Range) -> Range {
    Range { start: align_up(r.start, PAGE_SIZE), end: align_down(r.end, PAGE_SIZE) }
}
