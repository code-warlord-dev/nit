#!/usr/bin/env python3
"""Обложка «Нити» — рисуется кодом, без генераторов картинок.

Идея: слева — ночная тетрадь и её название, из слова «Нить» выходит золотая нить,
она проходит через «бусины»-заметки (мысль, решение, вопрос) и уходит в звёздное небо,
где заканчивается звездой-находкой. Память — это не архив, а умение возвращаться.

Запуск (нужен Pillow):

    python3 assets/cover.py            # создаст assets/cover.png (1920×1080)
    python3 assets/cover.py out.png    # свой путь
"""

from __future__ import annotations

import math
import random
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

# Размер финальной картинки и коэффициент суперсэмплинга.
W, H = 1920, 1080
S = 2

FONT_DIR = Path("/home/coder3/.local/share/fonts")
PT_SERIF = FONT_DIR / "pt-serif"
IBM_MONO = FONT_DIR / "ibm-plex-mono"

CREAM = (245, 235, 214)
CREAM_SOFT = (204, 190, 166)
GOLD = (245, 197, 106)
GOLD_PALE = (255, 233, 186)
AMBER = (255, 176, 74)
DIM = (126, 147, 169)

# Палитра фона (углы, сверху вниз, слева направо).
BG_TL = (6, 14, 25)
BG_TR = (10, 24, 40)
BG_BL = (8, 18, 30)
BG_BR = (12, 27, 41)


def px(v: float) -> int:
    return int(round(v * S))


def font(path: Path, size: float) -> ImageFont.FreeTypeFont:
    return ImageFont.truetype(str(path), px(size))


# ----------------------------------------------------------------------
# Фон
# ----------------------------------------------------------------------


def make_background() -> Image.Image:
    """Диагональный градиент из четырёх углов, растянутый бикубически."""
    sw, sh = 64, 36
    small = Image.new("RGB", (sw, sh))
    data = []
    for y in range(sh):
        fy = y / (sh - 1)
        for x in range(sw):
            fx = x / (sw - 1)
            top = [BG_TL[i] * (1 - fx) + BG_TR[i] * fx for i in range(3)]
            bottom = [BG_BL[i] * (1 - fx) + BG_BR[i] * fx for i in range(3)]
            data.append(tuple(round(top[i] * (1 - fy) + bottom[i] * fy) for i in range(3)))
    small.putdata(data)
    return small.resize((W * S, H * S), Image.Resampling.BICUBIC).convert("RGBA")


def add_warm_glow(canvas: Image.Image) -> None:
    """Тёплое пятно света там, где нить изгибается и собирает заметки."""
    layer = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(layer)
    cx, cy = px(1360), px(640)
    r = px(520)
    draw.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 165, 72, 30))
    layer = layer.filter(ImageFilter.GaussianBlur(px(130)))
    canvas.alpha_composite(layer)


def add_vignette(canvas: Image.Image) -> None:
    """Затемнение по краям, чтобы взгляд шёл к свету нити."""
    grad = Image.radial_gradient("L").resize(canvas.size, Image.Resampling.BICUBIC)
    # radial_gradient: 0 в центре, 255 по краям.
    alpha = grad.point(lambda v: int(v * 0.42))
    dark = Image.new("RGBA", canvas.size, (2, 6, 12, 0))
    dark.putalpha(alpha)
    canvas.alpha_composite(dark)


# ----------------------------------------------------------------------
# Тетрадные линии
# ----------------------------------------------------------------------


def _linear_mask(size: tuple[int, int], left: bool, max_value: int = 255) -> Image.Image:
    w, h = size
    row = [int(max_value * (x / max(w - 1, 1))) if left else int(max_value * (1 - x / max(w - 1, 1))) for x in range(w)]
    strip = Image.new("L", (w, 1))
    strip.putdata(row)
    return strip.resize((w, h), Image.Resampling.BILINEAR)


def add_notebook_lines(canvas: Image.Image) -> None:
    """Полупрозрачная разлиновка тетради внизу слева, растворяющаяся в ночи."""
    width, height = canvas.size
    layer = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(layer)

    line_color = (146, 170, 200, 255)
    x0, x1 = 88, 1320
    y = 704
    while y <= H:
        draw.line((px(x0), px(y), px(x1), px(y)), fill=line_color, width=px(1.2))
        y += 46
    # Поле слева — тёплая вертикальная линия.
    draw.line((px(92), px(660), px(92), px(H)), fill=(214, 165, 100, 255), width=px(1.6))

    # Маска: снизу непрозрачно, вверх и вправо — растворяется.
    vertical = Image.new("L", (1, height))
    col = []
    for yy in range(height):
        fy = yy / (height - 1)
        top = 660 / H
        bottom = 920 / H
        v = (fy - top) / (bottom - top)
        col.append(int(255 * max(0.0, min(1.0, v))))
    vertical.putdata(col)
    vertical = vertical.resize((width, height), Image.Resampling.BILINEAR)
    horizontal = Image.new("L", (width, 1))
    hrow = []
    for xx in range(width):
        fx = xx / (width - 1)
        a = 760 / W
        b = 1330 / W
        v = 1 - (fx - a) / (b - a)
        hrow.append(int(255 * max(0.0, min(1.0, v))))
    horizontal.putdata(hrow)
    horizontal = horizontal.resize((width, height), Image.Resampling.BILINEAR)
    mask = ImageChops.multiply(vertical, horizontal).point(lambda v: int(v * 0.34))
    layer.putalpha(mask)
    canvas.alpha_composite(layer)


# ----------------------------------------------------------------------
# Звёзды
# ----------------------------------------------------------------------


def sparkle_polygon(cx: float, cy: float, rv: float, rh: float, pinch: float = 0.16) -> list[tuple[float, float]]:
    """Четырёхлучевая звёздочка-искра."""
    return [
        (cx, cy - rv),
        (cx + rh * pinch, cy - rv * pinch),
        (cx + rh, cy),
        (cx + rh * pinch, cy + rv * pinch),
        (cx, cy + rv),
        (cx - rh * pinch, cy + rv * pinch),
        (cx - rh, cy),
        (cx - rh * pinch, cy - rv * pinch),
    ]


def add_stars(canvas: Image.Image) -> None:
    rng = random.Random(27)
    stars = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    glow = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(stars)
    gdraw = ImageDraw.Draw(glow)

    def in_text_zone(x: float, y: float) -> bool:
        return x < 1000 and 170 < y < 900

    def add_star(x: float, y: float, r: float, alpha: int, warm: bool = False) -> None:
        color = (255, 228, 178) if warm else (216, 230, 247)
        cx, cy = x * S, y * S
        rr = max(r * S, 0.8)
        draw.ellipse((cx - rr, cy - rr, cx + rr, cy + rr), fill=(*color, alpha))
        if r >= 1.3:
            gr = rr * 3.4
            gdraw.ellipse((cx - gr, cy - gr, cx + gr, cy + gr), fill=(*color, max(12, alpha // 6)))

    # Рассеянное звёздное поле по всему небу.
    for _ in range(230):
        x, y = rng.uniform(20, W - 20), rng.uniform(20, H - 20)
        if in_text_zone(x, y):
            continue
        if y > 760 and x < 1320 and rng.random() < 0.7:
            continue  # в зоне тетради звёзд почти нет
        r = rng.choice([0.55, 0.7, 0.85, 1.0, 1.25, 1.6])
        alpha = rng.randint(45, 190)
        add_star(x, y, r, alpha, warm=rng.random() < 0.3)

    # Плотнее — в верхней правой части, куда ведёт нить.
    for _ in range(95):
        x, y = rng.uniform(980, W - 30), rng.uniform(40, 640)
        r = rng.choice([0.6, 0.8, 1.0, 1.35, 1.8])
        add_star(x, y, r, rng.randint(60, 220), warm=rng.random() < 0.35)

    # Несколько крупных искр-созвездий.
    big_sparks = [
        (1180, 170, 13, 220, False),
        (1580, 96, 9, 190, True),
        (1840, 380, 11, 200, False),
        (1870, 690, 8, 160, True),
        (1250, 420, 7, 150, True),
        (480, 120, 8, 120, False),
        (1090, 250, 6, 140, False),
    ]
    for x, y, r, alpha, warm in big_sparks:
        color = (255, 233, 190) if warm else (225, 236, 250)
        poly = sparkle_polygon(x * S, y * S, r * S, r * 0.82 * S)
        draw.polygon(poly, fill=(*color, alpha))
        gr = r * 2.2 * S
        gdraw.ellipse((x * S - gr, y * S - gr, x * S + gr, y * S + gr), fill=(*color, 34))

    glow = glow.filter(ImageFilter.GaussianBlur(px(6)))
    canvas.alpha_composite(glow)
    canvas.alpha_composite(stars)


# ----------------------------------------------------------------------
# Нить
# ----------------------------------------------------------------------


def catmull_rom(points: list[tuple[float, float]], samples_per_segment: int = 90) -> list[list[tuple[float, float]]]:
    """Центростремительный сплайн Catmull-Rom; возвращает список сегментов."""
    pts = [points[0], *points, points[-1]]
    segments: list[list[tuple[float, float]]] = []
    for i in range(1, len(pts) - 2):
        p0, p1, p2, p3 = pts[i - 1], pts[i], pts[i + 1], pts[i + 2]

        def knot(a: tuple[float, float], b: tuple[float, float]) -> float:
            return max(math.hypot(b[0] - a[0], b[1] - a[1]) ** 0.5, 1e-6)

        t0 = 0.0
        t1 = t0 + knot(p0, p1)
        t2 = t1 + knot(p1, p2)
        t3 = t2 + knot(p2, p3)
        seg: list[tuple[float, float]] = []
        for j in range(samples_per_segment):
            t = t1 + (t2 - t1) * j / samples_per_segment
            a1 = (
                (t1 - t) / (t1 - t0) * p0[0] + (t - t0) / (t1 - t0) * p1[0],
                (t1 - t) / (t1 - t0) * p0[1] + (t - t0) / (t1 - t0) * p1[1],
            )
            a2 = (
                (t2 - t) / (t2 - t1) * p1[0] + (t - t1) / (t2 - t1) * p2[0],
                (t2 - t) / (t2 - t1) * p1[1] + (t - t1) / (t2 - t1) * p2[1],
            )
            a3 = (
                (t3 - t) / (t3 - t2) * p2[0] + (t - t2) / (t3 - t2) * p3[0],
                (t3 - t) / (t3 - t2) * p2[1] + (t - t2) / (t3 - t2) * p3[1],
            )
            b1 = (
                (t2 - t) / (t2 - t0) * a1[0] + (t - t0) / (t2 - t0) * a2[0],
                (t2 - t) / (t2 - t0) * a1[1] + (t - t0) / (t2 - t0) * a2[1],
            )
            b2 = (
                (t3 - t) / (t3 - t1) * a2[0] + (t - t1) / (t3 - t1) * a3[0],
                (t3 - t) / (t3 - t1) * a2[1] + (t - t1) / (t3 - t1) * a3[1],
            )
            c = (
                (t2 - t) / (t2 - t1) * b1[0] + (t - t1) / (t2 - t1) * b2[0],
                (t2 - t) / (t2 - t1) * b1[1] + (t - t1) / (t2 - t1) * b2[1],
            )
            seg.append(c)
        seg.append(p2)
        segments.append(seg)
    return segments


def draw_thread(canvas: Image.Image, segments: list[list[tuple[float, float]]]) -> None:
    """Золотая нить: мягкое свечение + светлое ядро с плавной толщиной."""
    flat = [p for seg in segments for p in seg]
    n = len(flat)

    glow_wide = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    glow_near = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    core = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    gw, gn, cd = ImageDraw.Draw(glow_wide), ImageDraw.Draw(glow_near), ImageDraw.Draw(core)

    for i, (x, y) in enumerate(flat):
        t = i / max(n - 1, 1)
        # Толщина растёт от тонкой нити у слова к более тёплой у звезды.
        r = 1.15 + 0.75 * t
        cx, cy = x * S, y * S

        def dot(drawer: ImageDraw.ImageDraw, radius: float, color: tuple[int, int, int, int]) -> None:
            drawer.ellipse((cx - radius, cy - radius, cx + radius, cy + radius), fill=color)

        dot(gw, r * 5.2 * S, (255, 158, 56, 42))
        dot(gn, r * 2.4 * S, (255, 190, 92, 86))
        dot(cd, r * S, (255, 235, 182, 255))

    glow_wide = glow_wide.filter(ImageFilter.GaussianBlur(px(16)))
    glow_near = glow_near.filter(ImageFilter.GaussianBlur(px(4.5)))
    canvas.alpha_composite(glow_wide)
    canvas.alpha_composite(glow_near)
    canvas.alpha_composite(core)


# ----------------------------------------------------------------------
# Текст и подписи
# ----------------------------------------------------------------------


def tracked_text(
    draw: ImageDraw.ImageDraw,
    x: float,
    y: float,
    text: str,
    fnt: ImageFont.FreeTypeFont,
    fill: tuple[int, int, int, int],
    tracking: float = 0.0,
) -> float:
    """Нарисовать текст с разрядкой; x, y — в финальных пикселях. Возвращает ширину."""
    cur = x * S
    for ch in text:
        draw.text((cur, y * S), ch, font=fnt, fill=fill)
        cur += fnt.getlength(ch) + tracking * S
    return (cur - x * S) / S - tracking


def draw_text_ink(
    draw: ImageDraw.ImageDraw,
    x: float,
    y_top: float,
    text: str,
    fnt: ImageFont.FreeTypeFont,
    fill: tuple[int, int, int, int],
) -> tuple[float, float]:
    """Нарисовать текст так, чтобы чернила начинались ровно в (x, y_top)."""
    bbox = draw.textbbox((0, 0), text, font=fnt)
    dx = x * S - bbox[0]
    dy = y_top * S - bbox[1]
    draw.text((dx, dy), text, font=fnt, fill=fill)
    return (bbox[2] - bbox[0]) / S, (bbox[3] - bbox[1]) / S


def draw_centered_text(
    draw: ImageDraw.ImageDraw,
    cx: float,
    y_top: float,
    text: str,
    fnt: ImageFont.FreeTypeFont,
    fill: tuple[int, int, int, int],
) -> None:
    bbox = draw.textbbox((0, 0), text, font=fnt)
    w = (bbox[2] - bbox[0]) / S
    draw_text_ink(draw, cx - w / 2, y_top, text, fnt, fill)


# ----------------------------------------------------------------------
# Бусины-заметки и звезда
# ----------------------------------------------------------------------


def draw_bead(canvas: Image.Image, cx: float, cy: float, kind: str, label: str, label_dx: float = 0, label_dy: float = 38) -> None:
    glow = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.ellipse(
        (px(cx - 52), px(cy - 52), px(cx + 52), px(cy + 52)),
        fill=(255, 178, 76, 52),
    )
    glow = glow.filter(ImageFilter.GaussianBlur(px(20)))
    canvas.alpha_composite(glow)

    layer = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    r = 21
    # Тень-ободок и тёмная сердцевина бусины.
    d.ellipse((px(cx - r - 4), px(cy - r - 4), px(cx + r + 4), px(cy + r + 4)), fill=(255, 196, 110, 28))
    d.ellipse((px(cx - r), px(cy - r), px(cx + r), px(cy + r)), fill=(9, 21, 35, 255))
    d.ellipse((px(cx - r + 3), px(cy - r + 3), px(cx + r - 3), px(cy + r - 3)), fill=(13, 28, 44, 255))
    d.ellipse((px(cx - r), px(cy - r), px(cx + r), px(cy + r)), outline=(245, 197, 106, 255), width=px(2.4))

    if kind == "thought":
        # Мысль — тёплая точка.
        d.ellipse((px(cx - 4.2), px(cy - 4.2), px(cx + 4.2), px(cy + 4.2)), fill=(*GOLD_PALE, 255))
        d.ellipse((px(cx + 8), px(cy - 11), px(cx + 11.5), px(cy - 7.5)), fill=(*GOLD_PALE, 190))
    elif kind == "decision":
        # Решение — галочка.
        pts = [(px(cx - 9), px(cy + 0.5)), (px(cx - 2.5), px(cy + 7)), (px(cx + 10), px(cy - 7.5))]
        d.line(pts, fill=(*GOLD_PALE, 255), width=px(3.2), joint="curve")
        for x, y in pts:
            rr = px(1.6)
            d.ellipse((x - rr, y - rr, x + rr, y + rr), fill=(*GOLD_PALE, 255))
    elif kind == "question":
        f = font(PT_SERIF / "pt-serif-v19-cyrillic_latin-700.ttf", 27)
        bbox = d.textbbox((0, 0), "?", font=f)
        tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
        d.text(
            (px(cx) - tw / 2 - bbox[0], px(cy) - th / 2 - bbox[1] + px(1)),
            "?",
            font=f,
            fill=(*GOLD_PALE, 255),
        )
    canvas.alpha_composite(layer)

    # Подпись под бусиной.
    label_font = font(IBM_MONO / "ibm-plex-mono-v23-cyrillic_latin-regular.ttf", 17)
    bbox = ImageDraw.Draw(canvas).textbbox((0, 0), label, font=label_font)
    lw = (bbox[2] - bbox[0]) / S
    lx = cx + label_dx - lw / 2
    tracked_text(
        ImageDraw.Draw(canvas),
        lx,
        cy + label_dy,
        label,
        label_font,
        (226, 188, 118, 238),
        tracking=1.2,
    )


def draw_final_star(canvas: Image.Image, cx: float, cy: float, label: str = "находка") -> None:
    # Свечение.
    glow = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.ellipse((px(cx - 62), px(cy - 62), px(cx + 62), px(cy + 62)), fill=(255, 186, 84, 90))
    gd.ellipse((px(cx - 30), px(cy - 30), px(cx + 30), px(cy + 30)), fill=(255, 226, 160, 150))
    glow = glow.filter(ImageFilter.GaussianBlur(px(18)))
    canvas.alpha_composite(glow)

    layer = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    # Большая четырёхлучевая звезда.
    poly = sparkle_polygon(cx * S, cy * S, 34 * S, 26 * S, pinch=0.17)
    d.polygon(poly, fill=(*GOLD_PALE, 255))
    # Тонкие диагональные лучики.
    for ang in (45, 135):
        rad = math.radians(ang)
        length = 20 * S
        dx, dy = math.cos(rad) * length, math.sin(rad) * length
        d.line(
            (px(cx) - dx, px(cy) - dy, px(cx) + dx, px(cy) + dy),
            fill=(255, 233, 186, 140),
            width=px(1.3),
        )
    # Яркое ядро.
    d.ellipse((px(cx - 4), px(cy - 4), px(cx + 4), px(cy + 4)), fill=(255, 250, 236, 255))
    # Маленькие искры рядом.
    for sx, sy, sr in [(-42, 24, 4), (36, -30, 5), (44, 28, 3), (-30, -34, 2.6)]:
        p = sparkle_polygon(px(cx + sx), px(cy + sy), px(sr * 1.6), px(sr), 0.18)
        d.polygon(p, fill=(255, 228, 174, 210))
    canvas.alpha_composite(layer)

    label_font = font(IBM_MONO / "ibm-plex-mono-v23-cyrillic_latin-regular.ttf", 17)
    bbox = ImageDraw.Draw(canvas).textbbox((0, 0), label, font=label_font)
    lw = (bbox[2] - bbox[0]) / S
    tracked_text(
        ImageDraw.Draw(canvas),
        cx - lw / 2,
        cy + 54,
        label,
        label_font,
        (232, 194, 124, 242),
        tracking=1.2,
    )


# ----------------------------------------------------------------------
# Сборка
# ----------------------------------------------------------------------


def build() -> Image.Image:
    canvas = make_background()
    add_warm_glow(canvas)
    add_notebook_lines(canvas)
    add_stars(canvas)

    draw = ImageDraw.Draw(canvas)

    # --- Текстовый блок слева ---
    x_left = 140
    kicker_font = font(IBM_MONO / "ibm-plex-mono-v23-cyrillic_latin-regular.ttf", 21)
    # Маленький ромбик перед надзаголовком.
    diamond = [(px(x_left + 7), px(207)), (px(x_left + 14), px(218)), (px(x_left + 7), px(229)), (px(x_left), px(218))]
    draw.polygon(diamond, fill=(*GOLD, 235))
    tracked_text(draw, x_left + 28, 205, "ЛИЧНАЯ ПАМЯТЬ", kicker_font, (216, 172, 92, 255), tracking=7.5)

    title_font = font(PT_SERIF / "pt-serif-v19-cyrillic_latin-700.ttf", 258)
    title_w, title_h = draw_text_ink(draw, x_left - 4, 252, "Нить", title_font, (*CREAM, 255))

    subtitle_font = font(PT_SERIF / "pt-serif-v19-cyrillic_latin-regular.ttf", 37)
    subtitle_top = 252 + title_h + 34
    subtitle_w, _ = draw_text_ink(
        draw,
        x_left,
        subtitle_top,
        "личная память, которая переживает сессию",
        subtitle_font,
        (*CREAM_SOFT, 255),
    )

    # --- Нижняя подпись ---
    epigraph_font = font(PT_SERIF / "pt-serif-v19-cyrillic_latin-regular.ttf", 26)
    draw_text_ink(
        draw,
        x_left,
        936,
        "Память — это не архив, а умение возвращаться.",
        epigraph_font,
        (182, 169, 146, 235),
    )
    footer_font = font(IBM_MONO / "ibm-plex-mono-v23-cyrillic_latin-regular.ttf", 18)
    tracked_text(draw, x_left, 986, "nit · v0.2.0 · «Живая лента»", footer_font, (*DIM, 230), tracking=1.0)

    # --- Нить: начинается у конца слова «Нить» ---
    title_right = x_left - 4 + title_w
    start_x = title_right + 26
    start_y = 252 + title_h * 0.62
    points = [
        (start_x, start_y),
        (title_right + 188, 372),
        (1064, 512),
        (1020, 742),   # бусина «мысль»
        (1122, 902),
        (1372, 880),   # бусина «решение»
        (1484, 684),
        (1524, 528),   # бусина «вопрос»
        (1652, 392),
        (1712, 262),
        (1746, 172),   # звезда «находка»
    ]
    segments = catmull_rom(points, samples_per_segment=90)
    draw_thread(canvas, segments)

    # Бусины и звезда поверх нити.
    draw = ImageDraw.Draw(canvas)
    draw_bead(canvas, 1020, 742, "thought", "мысль")
    draw_bead(canvas, 1372, 880, "decision", "решение")
    draw_bead(canvas, 1524, 528, "question", "вопрос")
    draw_final_star(canvas, 1746, 172, "находка")

    # --- Зерно бумаги и виньетка ---
    add_vignette(canvas)
    final = canvas.convert("RGB").resize((W, H), Image.Resampling.LANCZOS)
    grain = Image.effect_noise((W, H), 17).convert("RGB")
    soft = ImageChops.soft_light(final, grain)
    final = Image.blend(final, soft, 0.32)
    return final


def main() -> None:
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).with_name("cover.png")
    image = build()
    image.save(out, "PNG", optimize=True)
    print(f"✓ Обложка сохранена: {out} ({out.stat().st_size / 1024:.0f} КиБ, {image.width}×{image.height})")


if __name__ == "__main__":
    main()
