package com.tyranor.runtime.livemaker;

import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.text.Layout;
import android.text.StaticLayout;
import android.text.TextDirectionHeuristics;
import android.text.TextPaint;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

final class StageText {
    /**
     * Game-supplied typeface (a font shipped next to the game archive) shared by every text
     * layout. It is set on the UI thread before scene content is decoded, and keeps the system
     * font when no usable font file exists.
     */
    private static volatile Typeface customTypeface;

    private final RectF area;
    private final RectF inner;
    private final StaticLayout layout;
    private final int background;
    private final int opacity;
    final String text;

    private StageText(String text, RectF area, Style style) {
        this.text = text;
        this.area = area;
        inner = new RectF(area.left + style.left, area.top + style.top,
                area.right - style.right, area.bottom - style.bottom);
        layout = style.layout(text, inner.width());
        background = style.background;
        opacity = style.opacity;
    }

    static List<StageText> messages(JSONObject scene, int width, int height) {
        List<StageText> result = new ArrayList<>();
        JSONArray messages = scene.optJSONArray("message_layers");
        if (messages == null) {
            String text = scene.optString("text");
            if (!text.isEmpty()) result.add(fallback(text, width, height));
            return result;
        }
        RectF stage = new RectF(0, 0, width, height);
        for (int index = 0; index < messages.length(); index++) {
            JSONObject item = messages.optJSONObject(index);
            if (item == null || !item.optBoolean("visible", true)) continue;
            Style style = new Style(item, Math.max(16, height / 30), 0);
            if (style.opacity == 0) continue;
            String text = item.optString("text");
            float left = item.optInt("x");
            float top = item.optInt("y");
            RectF area = new RectF(left, top, left + item.optInt("width"), top + item.optInt("height"));
            if (area.isEmpty()) {
                if (!text.isEmpty()) result.add(fallback(text, width, height));
            } else if (RectF.intersects(stage, area) && (!text.isEmpty() || style.background != 0)) {
                result.add(new StageText(text, area, style));
            }
        }
        return result;
    }

    /** Shared game typeface; must be set before scene text is built, may be null. */
    static void setCustomTypeface(Typeface typeface) {
        customTypeface = typeface;
    }

    /**
     * Resolves one typeface variant. A game font is the base for every requested style so its
     * glyphs (including Private Use Area glyphs) are used even for bold/italic variants; without
     * one the generic family keeps the previous system font behaviour.
     */
    private static Typeface typeface(String family, int style) {
        Typeface custom = customTypeface;
        return custom != null ? Typeface.create(custom, style) : Typeface.create(family, style);
    }

    private static StageText fallback(String text, int width, int height) {
        int inset = Math.max(8, height / 30);
        Style style = new Style(null, Math.max(16, height / 28), inset);
        RectF area = new RectF(inset, height * 0.70f, width - inset, height - inset);
        StaticLayout layout = style.layout(text, area.width() - 2 * inset);
        if (layout != null) {
            float neededTop = area.bottom - layout.getHeight() - 2 * inset;
            area.top = Math.max(inset, Math.min(area.top, neededTop));
        }
        return new StageText(text, area, style);
    }

    static RectF messageBounds(List<StageText> messages) {
        RectF bounds = new RectF();
        for (StageText message : messages) {
            if (!message.text.isEmpty() && !message.inner.isEmpty()) bounds.union(message.inner);
        }
        return bounds;
    }

    void draw(Canvas canvas, Paint paint) {
        int layer = opacity < 255 ? canvas.saveLayerAlpha(area, opacity) : -1;
        if (background != 0) {
            paint.setColor(background);
            canvas.drawRect(area, paint);
        }
        drawLayout(canvas, layout, inner);
        if (layer != -1) canvas.restoreToCount(layer);
    }

    private static void drawLayout(Canvas canvas, StaticLayout layout, RectF bounds) {
        if (layout == null || bounds.isEmpty()) return;
        int save = canvas.save();
        canvas.clipRect(bounds);
        canvas.translate(bounds.left, bounds.top);
        layout.draw(canvas);
        canvas.restoreToCount(save);
    }

    private static final class Style {
        final TextPaint foreground;
        final int size;
        final int spacing;
        final int left;
        final int top;
        final int right;
        final int bottom;
        final int background;
        final int opacity;
        final Layout.Alignment alignment;

        Style(JSONObject item, int defaultSize, int defaultMargin) {
            boolean fallback = item == null;
            JSONObject style = fallback ? new JSONObject() : item;
            size = Math.max(1, style.optInt("font_size", defaultSize));
            spacing = style.optInt("line_spacing", fallback ? size / 6 : 0);
            left = Math.max(0, style.optInt("margin_left", defaultMargin));
            top = Math.max(0, style.optInt("margin_top", defaultMargin));
            right = Math.max(0, style.optInt("margin_right", defaultMargin));
            bottom = Math.max(0, style.optInt("margin_bottom", defaultMargin));
            opacity = Math.max(0, Math.min(255, style.optInt("opacity", 255)));
            background = color(style, "background_color", fallback ? 0xc6101015 : 0);
            String align = style.optString("align");
            alignment = "center".equals(align) ? Layout.Alignment.ALIGN_CENTER
                    : "right".equals(align) ? Layout.Alignment.ALIGN_OPPOSITE : Layout.Alignment.ALIGN_NORMAL;
            foreground = new TextPaint(Paint.ANTI_ALIAS_FLAG | Paint.SUBPIXEL_TEXT_FLAG);
            foreground.setTextSize(size);
            foreground.setColor(color(style, "color", Color.WHITE));
            String family = style.optString("font_family").toLowerCase(Locale.ROOT);
            String font = family.contains("mincho") || family.contains("明朝") || family.equals("serif")
                    || family.contains("times") ? "serif"
                    : family.contains("courier") || family.equals("monospace") ? "monospace" : "sans-serif";
            foreground.setTypeface(typeface(font, Typeface.NORMAL));
            int shadow = style.optInt("shadow_size", fallback ? 1 : 0);
            if (shadow > 0) {
                int color = color(style, "shadow_color", Color.BLACK);
                foreground.setShadowLayer(1, shadow, shadow, color);
            }
        }

        StaticLayout layout(String text, float width) {
            if (text.isEmpty() || width < 1f) return null;
            return StaticLayout.Builder.obtain(text, 0, text.length(), foreground, (int) width)
                    .setAlignment(alignment)
                    .setTextDirection(TextDirectionHeuristics.FIRSTSTRONG_LTR)
                    .setIncludePad(false)
                    .setLineSpacing(Math.max(1 - size, spacing), 1f)
                    .setBreakStrategy(Layout.BREAK_STRATEGY_SIMPLE)
                    .setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
                    .build();
        }

        private static int color(JSONObject style, String key, int fallback) {
            int color = fallback;
            String value = style.optString(key);
            if (value.startsWith("#")) {
                try {
                    color = Color.parseColor(value);
                } catch (IllegalArgumentException ignored) {
                    // Keep the default for an unrecognized color.
                }
            }
            return color;
        }
    }

    static final class Menu {
        private final List<Row> rows;
        private final RectF viewport;
        private final int background;
        private final int opacity;
        final float maxScroll;
        private final boolean fallback;

        private Menu(List<Row> rows, RectF viewport, int background, int opacity, float maxScroll,
                boolean fallback) {
            this.rows = rows;
            this.viewport = viewport;
            this.background = background;
            this.opacity = opacity;
            this.maxScroll = maxScroll;
            this.fallback = fallback;
        }

        static Menu load(JSONObject settings, String[] labels, RectF[] images, RectF messages,
                int width, int height) {
            Style style = new Style(settings, Math.max(18, height / 25), Math.max(8, height / 55));
            List<Row> rows = new ArrayList<>();
            JSONArray items = settings == null ? null : settings.optJSONArray("rows");
            boolean[] listed = new boolean[labels.length];
            if (items != null) {
                for (int item = 0; item < items.length(); item++) {
                    JSONObject row = items.optJSONObject(item);
                    if (row == null) continue;
                    int index = row.optInt("index", -1);
                    int ordinal = Math.max(0, row.optInt("row", item));
                    if (index == -1) {
                        rows.add(new Row(-1, row.optString("text"), ordinal));
                    } else if (index >= 0 && index < labels.length && images[index] == null && !listed[index]) {
                        rows.add(new Row(index, labels[index], ordinal));
                        listed[index] = true;
                    }
                }
            }
            for (int index = 0; index < labels.length; index++) {
                if (images[index] == null && !listed[index]) {
                    rows.add(new Row(index, labels[index], rows.size()));
                }
            }
            if (rows.isEmpty()) return null;

            int inset = Math.max(4, height / 40);
            int fontHeight = foregroundHeight(style.foreground);
            int rowSpacing = settings == null ? Math.max(10, style.spacing) : style.spacing;
            float naturalWidth = 0;
            for (Row row : rows) {
                naturalWidth = Math.max(naturalWidth, Layout.getDesiredWidth(row.text, style.foreground));
            }
            naturalWidth += style.left + style.right + (settings == null ? inset : 0);
            float menuWidth = settings == null ? naturalWidth
                    : settings.optInt("width", (int) Math.ceil(naturalWidth));
            if (menuWidth <= 0) menuWidth = naturalWidth;
            menuWidth = Math.max(1, Math.min(width - 2f * inset, menuWidth));
            float left = settings != null && settings.has("x") ? settings.optInt("x") : (width - menuWidth) / 2;
            menuWidth = Math.max(1, Math.min(width - left, menuWidth));
            float rowWidth = Math.max(1, menuWidth - style.left - style.right);
            float offset = style.top;
            int previousOrdinal = -1;
            for (Row row : rows) {
                int omitted = Math.max(0, row.ordinal - previousOrdinal - 1);
                float step = Math.max(1, style.size + rowSpacing);
                offset += omitted * step;
                row.layout = style.layout(row.text, rowWidth);
                float layoutHeight = row.layout == null ? fontHeight : row.layout.getHeight();
                float naturalHeight = Math.max(layoutHeight, fontHeight);
                float rowHeight = Math.max(1, Math.max(naturalHeight, style.size) + rowSpacing);
                row.area.set(left + style.left, offset, left + menuWidth - style.right, offset + rowHeight);
                row.textY = offset + Math.max(0, (rowHeight - layoutHeight) / 2);
                offset += rowHeight;
                previousOrdinal = row.ordinal;
            }
            float naturalHeight = offset + style.bottom;
            float top = inset;
            float bottom = height - inset;
            if (settings != null && settings.has("y")) {
                top = settings.optInt("y");
            } else if (messages.top > 0 && messages.top - inset > 2f * fontHeight) {
                bottom = Math.min(bottom, messages.top - inset);
            }
            float menuHeight = settings == null ? naturalHeight
                    : settings.optInt("height", (int) Math.ceil(naturalHeight));
            if (menuHeight <= 0) menuHeight = naturalHeight;
            menuHeight = Math.max(1, Math.min(bottom - top, menuHeight));
            if (settings == null || !settings.has("y")) top += (bottom - top - menuHeight) / 2;
            RectF viewport = new RectF(left, top, left + menuWidth, top + menuHeight);
            boolean automatic = settings == null || (!settings.has("x") && !settings.has("y")
                    && !settings.has("background_color"));
            int background = automatic ? 0xc6101015 : style.background;
            return new Menu(rows, viewport, background, style.opacity,
                    Math.max(0, naturalHeight - menuHeight), automatic);
        }

        private static int foregroundHeight(TextPaint foreground) {
            Paint.FontMetricsInt metrics = foreground.getFontMetricsInt();
            return metrics.descent - metrics.ascent;
        }

        float pageHeight() {
            return Math.max(1, viewport.height() - 24);
        }

        boolean contains(float x, float y) {
            return viewport.contains(x, y);
        }

        RectF bounds(int index, float scroll, boolean visibleOnly) {
            for (Row row : rows) {
                if (row.index != index) continue;
                RectF result = new RectF(row.area);
                result.offset(0, viewport.top - scroll);
                if (!visibleOnly || result.intersect(viewport)) return result;
            }
            return null;
        }

        float reveal(int index, float scroll) {
            RectF row = bounds(index, scroll, false);
            if (row == null) return scroll;
            if (row.top < viewport.top) return scroll + row.top - viewport.top;
            if (row.bottom > viewport.bottom) return scroll + Math.min(row.top - viewport.top,
                    row.bottom - viewport.bottom);
            return scroll;
        }

        void draw(Canvas canvas, Paint paint, float scroll) {
            if (opacity == 0) return;
            int layer = opacity < 255 ? canvas.saveLayerAlpha(viewport, opacity) : -1;
            if (background != 0) {
                paint.setColor(background);
                if (fallback) canvas.drawRoundRect(viewport, 4, 4, paint);
                else canvas.drawRect(viewport, paint);
            }
            int save = canvas.save();
            canvas.clipRect(viewport);
            canvas.translate(0, viewport.top - scroll);
            boolean first = true;
            for (Row row : rows) {
                if (fallback && !first) {
                    paint.setColor(0x33ffffff);
                    canvas.drawRect(row.area.left, row.area.top, row.area.right, row.area.top + 1f, paint);
                }
                first = false;
                if (row.layout == null) continue;
                RectF textBounds = new RectF(row.area.left, row.textY, row.area.right,
                        Math.max(row.area.bottom, row.textY + row.layout.getHeight()));
                if (row.index < 0) {
                    int disabled = canvas.saveLayerAlpha(textBounds, 128);
                    drawLayout(canvas, row.layout, textBounds);
                    canvas.restoreToCount(disabled);
                } else {
                    drawLayout(canvas, row.layout, textBounds);
                }
            }
            canvas.restoreToCount(save);
            if (layer != -1) canvas.restoreToCount(layer);
        }

        private static final class Row {
            final int index;
            final String text;
            final int ordinal;
            final RectF area = new RectF();
            StaticLayout layout;
            float textY;

            Row(int index, String text, int ordinal) {
                this.index = index;
                this.text = text;
                this.ordinal = ordinal;
            }
        }
    }
}
