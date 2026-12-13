package com.tyranor.runtime.livemaker;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.graphics.drawable.BitmapDrawable;
import android.graphics.drawable.Drawable;
import android.text.Layout;
import android.text.SpannableStringBuilder;
import android.text.Spanned;
import android.text.StaticLayout;
import android.text.TextDirectionHeuristics;
import android.text.TextPaint;
import android.text.style.AbsoluteSizeSpan;
import android.text.style.AlignmentSpan;
import android.text.style.CharacterStyle;
import android.text.style.ForegroundColorSpan;
import android.text.style.ImageSpan;
import android.text.style.LeadingMarginSpan;
import android.text.style.StrikethroughSpan;
import android.text.style.UnderlineSpan;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

final class StageText {
    private static final int MAX_CHAR_DELAY_MS = 120;
    private static final int LINK_COLOR = 0xff7ec8ff;

    interface ImageLoader {
        Bitmap load(String source);
    }

    /**
     * Game-supplied typeface (a font shipped next to the game archive) shared by every text
     * layout. It is set on the UI thread before scene content is decoded, and keeps the system
     * font when no usable font file exists.
     */
    private static volatile Typeface customTypeface;

    private final RectF area;
    private final RectF inner;
    private final Style style;
    private final CharSequence richContent;
    private final StaticLayout layout;
    private final int background;
    private final int opacity;
    private final List<LinkRegion> links;
    private final List<RubyMark> rubies;
    private final long[] charRevealMs;
    final long typewriterDurationMs;
    final String text;
    private int cachedRevealCount = -1;
    private StaticLayout cachedRevealLayout;

    private StageText(String text, CharSequence richContent, RectF area, Style style,
            List<LinkRegion> links, List<RubyMark> rubies, long[] charRevealMs,
            long typewriterDurationMs) {
        this.text = text;
        this.richContent = richContent;
        this.area = area;
        this.style = style;
        inner = new RectF(area.left + style.left, area.top + style.top,
                area.right - style.right, area.bottom - style.bottom);
        layout = style.layout(richContent, inner.width());
        background = style.background;
        opacity = style.opacity;
        this.links = links;
        this.rubies = rubies;
        this.charRevealMs = charRevealMs;
        this.typewriterDurationMs = typewriterDurationMs;
    }

    static List<StageText> messages(JSONObject scene, int width, int height) {
        return messages(scene, width, height, null);
    }

    static List<StageText> messages(JSONObject scene, int width, int height, ImageLoader loader) {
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
            JSONArray spans = item.optJSONArray("spans");
            boolean hasRich = spans != null && spans.length() > 0;
            float left = item.optInt("x");
            float top = item.optInt("y");
            RectF area = new RectF(left, top, left + item.optInt("width"), top + item.optInt("height"));
            if (area.isEmpty()) {
                if (!text.isEmpty() || hasRich) {
                    result.add(fallback(text, width, height));
                }
            } else if (RectF.intersects(stage, area) && (!text.isEmpty() || hasRich || style.background != 0)) {
                if (hasRich) {
                    result.add(buildRich(text, spans, area, style, loader));
                } else {
                    result.add(new StageText(text, text, area, style, new ArrayList<LinkRegion>(),
                            new ArrayList<RubyMark>(), null, 0));
                }
            }
        }
        return result;
    }

    private static StageText buildRich(String plainText, JSONArray spans, RectF area, Style style,
            ImageLoader loader) {
        SpannableStringBuilder builder = new SpannableStringBuilder();
        List<LinkRegion> links = new ArrayList<>();
        List<RubyMark> rubies = new ArrayList<>();
        List<Long> revealTimes = new ArrayList<>();
        long elapsedMs = 0;
        boolean hasTypewriter = false;

        for (int i = 0; i < spans.length(); i++) {
            JSONObject span = spans.optJSONObject(i);
            if (span == null) continue;
            int start = builder.length();
            int speedMs = Math.max(0, Math.min(MAX_CHAR_DELAY_MS, span.optInt("speed_ms", 0)));
            if (speedMs > 0) hasTypewriter = true;

            JSONObject imageObj = span.optJSONObject("image");
            if (imageObj != null) {
                String source = imageObj.optString("source");
                builder.append("\uFFFC");
                int end = builder.length();
                elapsedMs += speedMs;
                revealTimes.add(elapsedMs);
                Bitmap bmp = loader == null || source.isEmpty() ? null : loader.load(source);
                if (bmp != null && bmp.getWidth() > 0 && bmp.getHeight() > 0) {
                    int mLeft = Math.max(0, imageObj.optInt("margin_left", 0));
                    int mRight = Math.max(0, imageObj.optInt("margin_right", 0));
                    int mTop = Math.max(0, imageObj.optInt("margin_top", 0));
                    int mBottom = Math.max(0, imageObj.optInt("margin_bottom", 0));
                    Drawable drawable = new BitmapDrawable((android.content.res.Resources) null, bmp);
                    drawable.setBounds(mLeft, mTop, mLeft + bmp.getWidth(), mTop + bmp.getHeight());
                    String align = imageObj.optString("align");
                    int vAlign = "bottom".equals(align) ? ImageSpan.ALIGN_BOTTOM : ImageSpan.ALIGN_BASELINE;
                    builder.setSpan(new PaddedImageSpan(drawable, vAlign, mLeft, mRight, mTop, mBottom),
                            start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                }
                int linkIndex = span.optInt("link_index", -1);
                if (linkIndex >= 0) {
                    links.add(new LinkRegion(start, end, linkIndex));
                }
                continue;
            }

            String segment = span.optString("text");
            if (segment.isEmpty()) continue;
            builder.append(segment);
            int end = builder.length();
            for (int ch = 0; ch < segment.length(); ch++) {
                char c = segment.charAt(ch);
                if (c != '\n' && c != '\r') {
                    elapsedMs += speedMs;
                }
                revealTimes.add(elapsedMs);
            }

            int fgColor = Style.color(span, "color", Integer.MIN_VALUE);
            int linkIndex = span.optInt("link_index", -1);
            if (fgColor != Integer.MIN_VALUE) {
                builder.setSpan(new ForegroundColorSpan(fgColor), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            } else if (linkIndex >= 0) {
                builder.setSpan(new ForegroundColorSpan(LINK_COLOR), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            int fontSize = span.optInt("font_size", 0);
            if (fontSize > 0) {
                builder.setSpan(new AbsoluteSizeSpan(fontSize, false), start, end,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            boolean bold = span.optBoolean("bold", false);
            boolean italic = span.optBoolean("italic", false);
            String family = span.optString("font_family");
            if (bold || italic || !family.isEmpty()) {
                int tfStyle = (bold ? Typeface.BOLD : 0) | (italic ? Typeface.ITALIC : 0);
                String generic = family.isEmpty() ? null : Style.genericFamily(family);
                builder.setSpan(new FontStyleSpan(generic, tfStyle), start, end,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            if (span.optBoolean("underline", false) || linkIndex >= 0) {
                builder.setSpan(new UnderlineSpan(), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }
            if (span.optBoolean("strikeout", false)) {
                builder.setSpan(new StrikethroughSpan(), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            int shadowColor = Style.color(span, "shadow_color", Integer.MIN_VALUE);
            int outlineColor = Style.color(span, "outline_color", Integer.MIN_VALUE);
            if (shadowColor != Integer.MIN_VALUE || outlineColor != Integer.MIN_VALUE) {
                int effectColor = shadowColor != Integer.MIN_VALUE ? shadowColor : outlineColor;
                float radius = outlineColor != Integer.MIN_VALUE ? 2f : 1.5f;
                float offset = shadowColor != Integer.MIN_VALUE ? 1.5f : 0f;
                builder.setSpan(new ShadowSpan(radius, offset, offset, effectColor), start, end,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            String align = span.optString("align");
            if (!align.isEmpty()) {
                Layout.Alignment alignment = "center".equals(align) ? Layout.Alignment.ALIGN_CENTER
                        : "right".equals(align) ? Layout.Alignment.ALIGN_OPPOSITE : Layout.Alignment.ALIGN_NORMAL;
                builder.setSpan(new AlignmentSpan.Standard(alignment), start, end,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            int padLeft = Math.max(0, span.optInt("pad_left", 0));
            if (padLeft > 0) {
                builder.setSpan(new LeadingMarginSpan.Standard(padLeft), start, end,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }

            String ruby = span.optString("ruby");
            if (!ruby.isEmpty()) {
                int rubyColor = fgColor != Integer.MIN_VALUE ? fgColor : style.foreground.getColor();
                float rubySize = Math.max(8f, (fontSize > 0 ? fontSize : style.size) * 0.45f);
                rubies.add(new RubyMark(start, end, ruby, rubyColor, rubySize));
            }

            if (linkIndex >= 0) {
                links.add(new LinkRegion(start, end, linkIndex));
            }
        }

        long[] schedule = null;
        long totalDuration = 0;
        if (hasTypewriter && elapsedMs > 0) {
            schedule = new long[revealTimes.size()];
            for (int i = 0; i < revealTimes.size(); i++) {
                schedule[i] = revealTimes.get(i);
            }
            totalDuration = elapsedMs;
        }
        CharSequence content = builder.length() > 0 ? builder : plainText;
        return new StageText(plainText, content, area, style, links, rubies, schedule, totalDuration);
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
        return custom != null ? Typeface.create(custom, style)
                : Typeface.create(family == null ? "sans-serif" : family, style);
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
        return new StageText(text, text, area, style, new ArrayList<LinkRegion>(),
                new ArrayList<RubyMark>(), null, 0);
    }

    static RectF messageBounds(List<StageText> messages) {
        RectF bounds = new RectF();
        for (StageText message : messages) {
            if ((!message.text.isEmpty() || message.richContent.length() > 0) && !message.inner.isEmpty()) {
                bounds.union(message.inner);
            }
        }
        return bounds;
    }

    boolean hasLinks() {
        return !links.isEmpty();
    }

    /** Returns the TpWord link index at logical coordinates (x, y), or -1 if none. */
    int linkAt(float logicalX, float logicalY) {
        if (links.isEmpty() || layout == null || !inner.contains(logicalX, logicalY)) {
            return -1;
        }
        float localX = logicalX - inner.left;
        float localY = logicalY - inner.top;
        int line = layout.getLineForVertical((int) localY);
        if (line < 0 || line >= layout.getLineCount()) return -1;
        if (localX < layout.getLineLeft(line) || localX > layout.getLineRight(line)) return -1;
        int offset = layout.getOffsetForHorizontal(line, localX);
        for (LinkRegion region : links) {
            if (offset >= region.start && offset < region.end) {
                return region.linkIndex;
            }
        }
        return -1;
    }

    void draw(Canvas canvas, Paint paint) {
        draw(canvas, paint, Long.MAX_VALUE);
    }

    void draw(Canvas canvas, Paint paint, long elapsedMs) {
        int layer = opacity < 255 ? canvas.saveLayerAlpha(area, opacity) : -1;
        if (background != 0) {
            paint.setColor(background);
            canvas.drawRect(area, paint);
        }
        int visibleChars = revealedCharCount(elapsedMs);
        StaticLayout targetLayout = layoutForVisible(visibleChars);
        drawLayout(canvas, targetLayout, inner);
        if (targetLayout != null && !rubies.isEmpty() && !inner.isEmpty()) {
            drawRubies(canvas, targetLayout, visibleChars);
        }
        if (layer != -1) canvas.restoreToCount(layer);
    }

    private int revealedCharCount(long elapsedMs) {
        if (charRevealMs == null || elapsedMs >= typewriterDurationMs) {
            return richContent.length();
        }
        int count = 0;
        while (count < charRevealMs.length && charRevealMs[count] <= elapsedMs) {
            count++;
        }
        return count;
    }

    private StaticLayout layoutForVisible(int visibleChars) {
        if (layout == null || visibleChars >= richContent.length()) {
            return layout;
        }
        if (visibleChars == cachedRevealCount && cachedRevealLayout != null) {
            return cachedRevealLayout;
        }
        SpannableStringBuilder masked = new SpannableStringBuilder(richContent);
        if (visibleChars < masked.length()) {
            masked.setSpan(new HiddenSpan(), visibleChars, masked.length(),
                    Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        }
        cachedRevealCount = visibleChars;
        cachedRevealLayout = style.layout(masked, inner.width());
        return cachedRevealLayout;
    }

    private void drawRubies(Canvas canvas, StaticLayout targetLayout, int visibleChars) {
        int save = canvas.save();
        canvas.clipRect(area);
        canvas.translate(inner.left, inner.top);
        TextPaint rubyPaint = new TextPaint(Paint.ANTI_ALIAS_FLAG | Paint.SUBPIXEL_TEXT_FLAG);
        rubyPaint.setTypeface(style.foreground.getTypeface());
        rubyPaint.setTextAlign(Paint.Align.CENTER);
        for (RubyMark mark : rubies) {
            if (mark.start >= visibleChars || mark.start >= targetLayout.getText().length()) continue;
            int end = Math.min(mark.end, targetLayout.getText().length());
            if (end <= mark.start) continue;
            int line = targetLayout.getLineForOffset(mark.start);
            float xStart = targetLayout.getPrimaryHorizontal(mark.start);
            int endOnLine = Math.min(end, targetLayout.getLineEnd(line));
            float xEnd = endOnLine > mark.start
                    ? targetLayout.getPrimaryHorizontal(Math.max(mark.start, endOnLine - 1))
                            + style.foreground.measureText(targetLayout.getText(),
                                    Math.max(mark.start, endOnLine - 1), endOnLine)
                    : xStart;
            float cx = (xStart + xEnd) * 0.5f;
            float baselineY = targetLayout.getLineTop(line) + mark.size * 0.85f;
            rubyPaint.setColor(mark.color);
            rubyPaint.setTextSize(mark.size);
            canvas.drawText(mark.text, cx, baselineY, rubyPaint);
        }
        canvas.restoreToCount(save);
    }

    private static void drawLayout(Canvas canvas, StaticLayout layout, RectF bounds) {
        if (layout == null || bounds.isEmpty()) return;
        int save = canvas.save();
        canvas.clipRect(bounds);
        canvas.translate(bounds.left, bounds.top);
        layout.draw(canvas);
        canvas.restoreToCount(save);
    }

    private static final class LinkRegion {
        final int start;
        final int end;
        final int linkIndex;

        LinkRegion(int start, int end, int linkIndex) {
            this.start = start;
            this.end = end;
            this.linkIndex = linkIndex;
        }
    }

    private static final class RubyMark {
        final int start;
        final int end;
        final String text;
        final int color;
        final float size;

        RubyMark(int start, int end, String text, int color, float size) {
            this.start = start;
            this.end = end;
            this.text = text;
            this.color = color;
            this.size = size;
        }
    }

    private static final class FontStyleSpan extends CharacterStyle {
        private final String family;
        private final int tfStyle;

        FontStyleSpan(String family, int tfStyle) {
            this.family = family;
            this.tfStyle = tfStyle;
        }

        @Override
        public void updateDrawState(TextPaint tp) {
            Typeface base = family != null ? typeface(family, tfStyle)
                    : Typeface.create(tp.getTypeface(), tfStyle);
            tp.setTypeface(base);
        }
    }

    private static final class ShadowSpan extends CharacterStyle {
        private final float radius;
        private final float dx;
        private final float dy;
        private final int color;

        ShadowSpan(float radius, float dx, float dy, int color) {
            this.radius = radius;
            this.dx = dx;
            this.dy = dy;
            this.color = color;
        }

        @Override
        public void updateDrawState(TextPaint tp) {
            tp.setShadowLayer(radius, dx, dy, color);
        }
    }

    private static final class HiddenSpan extends CharacterStyle {
        @Override
        public void updateDrawState(TextPaint tp) {
            tp.setColor(Color.TRANSPARENT);
            tp.clearShadowLayer();
        }
    }

    private static final class PaddedImageSpan extends ImageSpan {
        private final int marginLeft;
        private final int marginRight;
        private final int marginTop;
        private final int marginBottom;

        PaddedImageSpan(Drawable drawable, int verticalAlignment, int marginLeft, int marginRight,
                int marginTop, int marginBottom) {
            super(drawable, verticalAlignment);
            this.marginLeft = marginLeft;
            this.marginRight = marginRight;
            this.marginTop = marginTop;
            this.marginBottom = marginBottom;
        }

        @Override
        public int getSize(Paint paint, CharSequence text, int start, int end,
                Paint.FontMetricsInt fm) {
            int width = super.getSize(paint, text, start, end, fm);
            if (fm != null) {
                fm.ascent -= marginTop;
                fm.top -= marginTop;
                fm.descent += marginBottom;
                fm.bottom += marginBottom;
            }
            return width + marginLeft + marginRight;
        }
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
            foreground.setTypeface(typeface(genericFamily(style.optString("font_family")), Typeface.NORMAL));
            int shadow = style.optInt("shadow_size", fallback ? 1 : 0);
            if (shadow > 0) {
                int color = color(style, "shadow_color", Color.BLACK);
                foreground.setShadowLayer(1, shadow, shadow, color);
            }
        }

        static String genericFamily(String raw) {
            String family = raw == null ? "" : raw.toLowerCase(Locale.ROOT);
            return family.contains("mincho") || family.contains("明朝") || family.equals("serif")
                    || family.contains("times") ? "serif"
                    : family.contains("courier") || family.equals("monospace") ? "monospace" : "sans-serif";
        }

        StaticLayout layout(CharSequence text, float width) {
            if (text == null || text.length() == 0 || width < 1f) return null;
            return StaticLayout.Builder.obtain(text, 0, text.length(), foreground, (int) width)
                    .setAlignment(alignment)
                    .setTextDirection(TextDirectionHeuristics.FIRSTSTRONG_LTR)
                    .setIncludePad(false)
                    .setLineSpacing(Math.max(1 - size, spacing), 1f)
                    .setBreakStrategy(Layout.BREAK_STRATEGY_SIMPLE)
                    .setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
                    .build();
        }

        static int color(JSONObject style, String key, int fallback) {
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
