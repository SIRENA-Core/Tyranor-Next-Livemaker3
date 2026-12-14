package com.tyranor.next.livemaker;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PorterDuff;
import android.graphics.PorterDuffXfermode;
import android.graphics.Rect;
import android.graphics.RectF;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.util.LruCache;
import android.view.GestureDetector;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.ViewParent;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.widget.ImageView;

import org.json.JSONArray;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.function.IntConsumer;

final class StageView extends ImageView {
    private static final int ART_MAX_EDGE = 1920;
    private static final String TAG = "LiveMakerRuntime";
    private static final int NO_NODE = 0;
    private static final int DIALOGUE = 1;
    private static final int FIRST_CHOICE = 2;

    interface SliderListener {
        void onSlide(String name, int value);
    }

    interface LinkListener {
        void onLink(int linkIndex);
    }

    interface TransformListener {
        void onTransformChanged(float originX, float originY, float scale);
    }

    private static final float SLIDER_HIT_PADDING = 8f;

    private final GestureDetector taps;
    private final IntConsumer choose;
    private final SliderListener slide;
    private final LinkListener linkListener;
    private TransformListener transformListener;
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
    private final AccessibilityManager accessibilityManager;
    private final StageNodes nodes = new StageNodes();
    private Content content;
    /**
     * Most recent normal gameplay frame (no choice menu, text input or finished overlay).
     * {@code SaveScreen} captures this instead of the immediately previous stage so a save
     * UI that is re-entered from its own menu does not screenshot itself.
     */
    private Content gameplaySnapshot;
    private boolean canAdvance;
    private int contentVersion;
    private long stageShownAtMs;
    private boolean typewriterSkipped;
    /** -1 = script default; 0..99 = speed scale; 100 = instant display. */
    private int textSpeedSetting = -1;
    private boolean screenEffectsEnabled = true;
    private Slider activeSlider;
    private int activeSliderVersion;
    private int activeSliderValue;
    private int keyVersion = -1;
    private int keyNode = NO_NODE;
    private int keyboardFocus = NO_NODE;
    private int accessibilityFocus = NO_NODE;
    private int hovered = NO_NODE;
    private float scroll;
    private float scale;
    private float originX;
    private float originY;

    StageView(Context context, IntConsumer choose, SliderListener slide, LinkListener linkListener) {
        super(context);
        this.choose = choose;
        this.slide = slide;
        this.linkListener = linkListener;
        accessibilityManager = context.getSystemService(AccessibilityManager.class);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_YES);
        setBackgroundColor(Color.BLACK);
        taps = new GestureDetector(context, new GestureDetector.SimpleOnGestureListener() {
            private int pressed = NO_NODE;
            private int pressedVersion;
            private int pressedLink = -1;
            private boolean menuDrag;

            @Override
            public boolean onDown(MotionEvent event) {
                pressed = nodeAt(event.getX(), event.getY());
                pressedVersion = contentVersion;
                pressedLink = linkAtScreen(event.getX(), event.getY());
                menuDrag = content != null && content.menu != null && content.menu.maxScroll > 0
                        && scale > 0 && content.menu.contains((event.getX() - originX) / scale,
                                (event.getY() - originY) / scale);
                return pressedLink >= 0 || actionable(pressed) || menuDrag || isTypewriterRunning();
            }

            @Override
            public boolean onScroll(MotionEvent down, MotionEvent event, float dx, float dy) {
                return menuDrag && pressedVersion == contentVersion && scale > 0 && scrollTo(scroll + dy / scale);
            }

            @Override
            public boolean onSingleTapUp(MotionEvent event) {
                if (pressedVersion != contentVersion) return false;
                if (pressedLink >= 0 && pressedLink == linkAtScreen(event.getX(), event.getY())
                        && linkListener != null) {
                    linkListener.onLink(pressedLink);
                    return true;
                }
                if (isTypewriterRunning() && pressed == DIALOGUE) {
                    typewriterSkipped = true;
                    invalidate();
                    return true;
                }
                return pressed == nodeAt(event.getX(), event.getY()) && activate(pressed);
            }
        });
        taps.setIsLongpressEnabled(false);
    }

    /**
     * @param content stage to display, or null to hide the stage
     * @param canAdvance whether tapping the stage advances the dialogue
     * @param baseEligible whether this frame belongs to a normal game scene and may become the
     *     {@code SaveScreen} base snapshot (false for choice menus, text input and end screens)
     */
    void show(Content content, boolean canAdvance, boolean baseEligible) {
        String oldDialogue = this.content == null ? "" : this.content.dialogue;
        boolean preserveDialogue = accessibilityFocus == DIALOGUE && content != null
                && (canAdvance || !content.dialogue.isEmpty());
        if (!preserveDialogue && accessibilityFocus != NO_NODE) {
            sendNodeEvent(accessibilityFocus, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
            accessibilityFocus = NO_NODE;
        }
        if (hovered != NO_NODE) sendNodeEvent(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
        hovered = NO_NODE;
        if (content != null && baseEligible) gameplaySnapshot = content;
        this.content = content;
        this.canAdvance = content != null && canAdvance && content.choices.length == 0;
        contentVersion++;
        stageShownAtMs = SystemClock.uptimeMillis();
        typewriterSkipped = false;
        activeSlider = null;
        scroll = 0;
        setVisibility(content == null ? GONE : VISIBLE);
        setEnabled(content != null);
        boolean hasChoices = content != null && content.choices.length > 0;
        setFocusable(content != null && (hasFocus() || this.canAdvance || hasChoices));
        if (!hasFocus()) keyboardFocus = NO_NODE;
        else if (this.canAdvance) keyboardFocus = DIALOGUE;
        else keyboardFocus = hasChoices ? FIRST_CHOICE : NO_NODE;
        updateTransform();
        invalidate();
        notifyContentChanged(AccessibilityNodeProvider.HOST_VIEW_ID, AccessibilityEvent.CONTENT_CHANGE_TYPE_SUBTREE);
        if (preserveDialogue && !oldDialogue.equals(content.dialogue)) {
            notifyContentChanged(DIALOGUE, AccessibilityEvent.CONTENT_CHANGE_TYPE_TEXT);
        }
    }

    /**
     * Debug aid for the native save import flow: logs each choice's on-screen
     * tap rectangle so the flow can be exercised with adb input taps.
     */
    void logChoices() {
        if (content == null || content.choices.length == 0) return;
        StringBuilder line = new StringBuilder("choice tap targets:");
        for (int index = 0; index < content.choices.length; index++) {
            Rect bounds = nodeBounds(FIRST_CHOICE + index);
            line.append(" [").append(index).append("] ")
                    .append(bounds.left).append(',').append(bounds.top).append('-')
                    .append(bounds.right).append(',').append(bounds.bottom).append(' ')
                    .append(content.choices[index]);
        }
        Log.i(TAG, line.toString());
    }

    @Override
    protected void onSizeChanged(int width, int height, int oldWidth, int oldHeight) {
        super.onSizeChanged(width, height, oldWidth, oldHeight);
        updateTransform();
    }

    void setTransformListener(TransformListener listener) {
        this.transformListener = listener;
        if (listener != null && scale > 0) {
            listener.onTransformChanged(originX, originY, scale);
        }
    }

    void setHostSettings(int textSpeed, boolean screenEffects) {
        textSpeedSetting = textSpeed;
        screenEffectsEnabled = screenEffects;
        invalidate();
    }

    private long effectiveElapsedMs() {
        if (typewriterSkipped || textSpeedSetting >= 100) return Long.MAX_VALUE;
        long raw = Math.max(0L, SystemClock.uptimeMillis() - stageShownAtMs);
        if (textSpeedSetting < 0) return raw;
        double multiplier = 0.25 * Math.pow(16.0, textSpeedSetting / 100.0);
        return Math.round(raw * multiplier);
    }

    private void updateTransform() {
        if (content == null) {
            scale = 0;
            if (transformListener != null) transformListener.onTransformChanged(0f, 0f, 0f);
            return;
        }
        scale = Math.min((float) getWidth() / content.width, (float) getHeight() / content.height);
        originX = (getWidth() - content.width * scale) / 2;
        originY = (getHeight() - content.height * scale) / 2;
        if (transformListener != null) transformListener.onTransformChanged(originX, originY, scale);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        if (content == null || scale <= 0) return;
        long elapsedMs = effectiveElapsedMs();
        int save = canvas.save();
        canvas.translate(originX, originY);
        canvas.scale(scale, scale);
        canvas.clipRect(0, 0, content.width, content.height);
        drawStage(canvas, content, paint, scroll, elapsedMs, screenEffectsEnabled);
        if (activeSlider != null && activeSliderVersion == contentVersion) {
            RectF preview = activeSlider.thumbRect(activeSliderValue);
            paint.setColor(0x99ffffff);
            paint.setStyle(Paint.Style.FILL);
            canvas.drawRect(preview, paint);
            paint.setColor(Color.WHITE);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(1.5f);
            canvas.drawRect(preview, paint);
            paint.setStyle(Paint.Style.FILL);
        }
        if (content.animated(screenEffectsEnabled)
                || (elapsedMs != Long.MAX_VALUE && content.typewriterDurationMs > 0
                && elapsedMs < content.typewriterDurationMs)) {
            postInvalidateOnAnimation();
        }
        canvas.restoreToCount(save);
        if (hasFocus() && !isInTouchMode() && actionable(keyboardFocus)) {
            Rect bounds = nodeBounds(keyboardFocus);
            if (!bounds.isEmpty()) {
                paint.setColor(Color.WHITE);
                paint.setStrokeWidth(2 * getResources().getDisplayMetrics().density);
                paint.setStyle(Paint.Style.STROKE);
                bounds.inset(2, 2);
                canvas.drawRect(bounds, paint);
                paint.setStyle(Paint.Style.FILL);
            }
        }
    }

    private boolean isTypewriterRunning() {
        if (content == null || typewriterSkipped || textSpeedSetting >= 100 || content.typewriterDurationMs <= 0) {
            return false;
        }
        return effectiveElapsedMs() < content.typewriterDurationMs;
    }

    private int linkAtScreen(float x, float y) {
        if (content == null || scale <= 0) return -1;
        float logicalX = (x - originX) / scale;
        float logicalY = (y - originY) / scale;
        return content.linkAt(logicalX, logicalY);
    }

    private static void drawPicture(Canvas canvas, Picture picture, Paint stagePaint) {
        if (picture.effect != null) {
            drawEffect(canvas, picture, stagePaint);
            return;
        }
        stagePaint.setColor(picture.color);
        stagePaint.setAlpha(picture.opacity);
        int saved = picture.clip == null ? -1 : canvas.save();
        if (saved != -1) canvas.clipRect(picture.clip);
        Bitmap frame = picture.frame();
        if (frame != null) {
            canvas.drawBitmap(frame, null, picture.area, stagePaint);
        } else {
            canvas.drawRect(picture.area, stagePaint);
        }
        if (saved != -1) canvas.restoreToCount(saved);
    }

    private static float hash01(int seed) {
        int x = seed * 0x27d4eb2d;
        x = (x ^ (x >>> 15)) * 0x85ebca6b;
        x = x ^ (x >>> 13);
        return (x & 0x7fffffff) / (float) 0x7fffffff;
    }

    private static void drawEffect(Canvas canvas, Picture picture, Paint stagePaint) {
        EffectSpec fx = picture.effect;
        if (picture.opacity <= 0) return;
        int saved = canvas.save();
        if (picture.clip != null) canvas.clipRect(picture.clip);
        canvas.clipRect(picture.area);
        float t = fx.paused ? 0f : (SystemClock.uptimeMillis() % 600_000L) / 1000f;
        float left = picture.area.left;
        float top = picture.area.top;
        float width = Math.max(1f, picture.area.width());
        float height = Math.max(1f, picture.area.height());
        Bitmap sprite = picture.frame();
        if ("wave".equals(fx.type)) {
            if (sprite != null) {
                stagePaint.setColor(Color.WHITE);
                stagePaint.setAlpha(picture.opacity);
                int strip = 4;
                float wavelen = Math.max(4f, fx.wavelen);
                float amp = Math.max(0f, fx.amp);
                int srcW = sprite.getWidth();
                int srcH = sprite.getHeight();
                Rect srcRect = new Rect();
                RectF dstRect = new RectF();
                for (int y = 0; y < Math.ceil(height); y += strip) {
                    float bandH = Math.min(strip, height - y);
                    int sy0 = Math.max(0, Math.min(srcH - 1, Math.round(y * srcH / height)));
                    int sy1 = Math.max(sy0 + 1, Math.min(srcH, Math.round((y + bandH) * srcH / height)));
                    float phase = (y + t * (40f + Math.abs(fx.scrollY))) / wavelen;
                    float dx = (float) Math.sin(phase * Math.PI * 2.0) * amp;
                    srcRect.set(0, sy0, srcW, sy1);
                    dstRect.set(left + dx, top + y, left + width + dx, top + y + bandH);
                    canvas.drawBitmap(sprite, srcRect, dstRect, stagePaint);
                }
            }
        } else if ("fire".equals(fx.type)) {
            int count = Math.max(8, Math.min(48, fx.count > 0 ? fx.count : 20));
            float speed = 0.6f + Math.max(10, Math.min(200, fx.power)) / 80f;
            int baseColor = fx.color != 0 ? fx.color : 0xffff7820;
            int baseR = Color.red(baseColor);
            int baseG = Color.green(baseColor);
            int baseB = Color.blue(baseColor);
            stagePaint.setStyle(Paint.Style.FILL);
            for (int i = 0; i < count; i++) {
                float seedX = hash01(i * 17 + 3);
                float seedPhase = hash01(i * 31 + 7);
                float seedSize = hash01(i * 43 + 11);
                float life = (t * speed * (0.7f + 0.6f * seedSize) + seedPhase) % 1f;
                float sway = (float) Math.sin((life * 5f + seedPhase * 6.28f)) * (width * 0.12f * life);
                float px = left + width * (0.18f + 0.64f * seedX) + sway;
                float py = top + height * (1f - life * 0.92f);
                float radius = Math.max(4f, Math.min(width, height) * (0.14f + 0.12f * seedSize) * (1f - life * 0.65f));
                int r = Math.min(255, Math.round(baseR + (255 - baseR) * (1f - life) * 0.6f));
                int g = Math.min(255, Math.round(baseG * (1f - life * 0.45f) + 120 * (1f - life) * (1f - life)));
                int b = Math.min(255, Math.round(baseB * (1f - life * 0.7f)));
                int alpha = Math.round(picture.opacity * (1f - life) * (life < 0.15f ? life / 0.15f : 1f) * 0.75f);
                stagePaint.setColor(Color.argb(Math.max(0, Math.min(255, alpha)), r, g, b));
                canvas.drawCircle(px, py, radius, stagePaint);
            }
        } else {
            // Default: particle emitter ("particle").
            int count = Math.max(4, Math.min(96, fx.count > 0 ? fx.count : 24));
            double rad = Math.toRadians(fx.angle);
            float vx = (float) Math.cos(rad);
            float vy = (float) Math.sin(rad);
            float speed = 24f + Math.max(0, Math.min(300, fx.power)) * 1.4f;
            int color = fx.color != 0 ? fx.color : Color.WHITE;
            stagePaint.setStyle(Paint.Style.FILL);
            RectF dst = new RectF();
            for (int i = 0; i < count; i++) {
                float sx = hash01(i * 19 + 1);
                float sy = hash01(i * 29 + 5);
                float sp = hash01(i * 37 + 13);
                float drift = t * speed * (0.6f + 0.8f * sp);
                float wobble = (float) Math.sin(t * 2.2f + i) * (fx.motion != 0 ? 14f : 6f);
                float px = ((sx * width + vx * drift + wobble) % width + width) % width;
                float py = ((sy * height + vy * drift) % height + height) % height;
                float pulse = 0.55f + 0.45f * (float) Math.sin(t * 3f + sp * 6.28f);
                int alpha = Math.round(picture.opacity * pulse * 0.85f);
                if (sprite != null) {
                    stagePaint.setColor(Color.WHITE);
                    stagePaint.setAlpha(Math.max(0, Math.min(255, alpha)));
                    float scaleSprite = 0.5f + 0.5f * sp;
                    float sw = Math.max(4f, sprite.getWidth() * scaleSprite);
                    float sh = Math.max(4f, sprite.getHeight() * scaleSprite);
                    dst.set(left + px - sw * 0.5f, top + py - sh * 0.5f,
                            left + px + sw * 0.5f, top + py + sh * 0.5f);
                    canvas.drawBitmap(sprite, null, dst, stagePaint);
                } else {
                    float radius = 2.5f + 4.5f * sp;
                    stagePaint.setColor(color);
                    stagePaint.setAlpha(Math.max(0, Math.min(255, alpha)));
                    canvas.drawCircle(left + px, top + py, radius, stagePaint);
                }
            }
        }
        canvas.restoreToCount(saved);
    }

    private static void drawTransitionPictures(Canvas canvas, Content stage, Paint stagePaint) {
        Content.TransitionSpec tx = stage.transition;
        int split = Math.max(0, Math.min(stage.pictures.size(), tx.splitIndex));
        for (int i = 0; i < split; i++) {
            drawPicture(canvas, stage.pictures.get(i), stagePaint);
        }
        if (split >= stage.pictures.size()) return;
        float p = Math.max(0f, Math.min(1f, tx.progressMilli / 1000f));
        if (p <= 0f) return;
        if (p >= 1f) {
            for (int i = split; i < stage.pictures.size(); i++) {
                drawPicture(canvas, stage.pictures.get(i), stagePaint);
            }
            return;
        }
        int width = stage.width;
        int height = stage.height;
        if (tx.maskAlpha != null) {
            int layer = canvas.saveLayer(0, 0, width, height, null);
            for (int i = split; i < stage.pictures.size(); i++) {
                drawPicture(canvas, stage.pictures.get(i), stagePaint);
            }
            Paint maskPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
            maskPaint.setXfermode(new PorterDuffXfermode(PorterDuff.Mode.DST_IN));
            canvas.drawBitmap(tx.maskAlpha, null, stage.area, maskPaint);
            canvas.restoreToCount(layer);
            return;
        }
        int save = canvas.save();
        boolean alphaLayer = false;
        switch (tx.wipe) {
            case 2: {
                // Horizontal wipe (left->right, or right->left when reversed).
                float edge = width * p;
                if (tx.reverse) canvas.clipRect(width - edge, 0, width, height);
                else canvas.clipRect(0, 0, edge, height);
                break;
            }
            case 3: {
                // Vertical wipe (top->bottom, or bottom->top when reversed).
                float edge = height * p;
                if (tx.reverse) canvas.clipRect(0, height - edge, width, height);
                else canvas.clipRect(0, 0, width, edge);
                break;
            }
            case 4: {
                // Horizontal blinds.
                int bands = tx.param0 > 0 ? Math.max(2, Math.min(32, tx.param0)) : 8;
                float bandH = (float) height / bands;
                Path clip = new Path();
                for (int b = 0; b < bands; b++) {
                    float top = b * bandH;
                    float h = bandH * p;
                    if (tx.reverse) clip.addRect(0, top + bandH - h, width, top + bandH, Path.Direction.CW);
                    else clip.addRect(0, top, width, top + h, Path.Direction.CW);
                }
                canvas.clipPath(clip);
                break;
            }
            case 5: {
                // Vertical blinds.
                int bands = tx.param0 > 0 ? Math.max(2, Math.min(32, tx.param0)) : 8;
                float bandW = (float) width / bands;
                Path clip = new Path();
                for (int b = 0; b < bands; b++) {
                    float left = b * bandW;
                    float w = bandW * p;
                    if (tx.reverse) clip.addRect(left + bandW - w, 0, left + bandW, height, Path.Direction.CW);
                    else clip.addRect(left, 0, left + w, height, Path.Direction.CW);
                }
                canvas.clipPath(clip);
                break;
            }
            case 6: {
                // Center box / iris wipe.
                float hw = width * 0.5f * (tx.reverse ? (1f - p) : p);
                float hh = height * 0.5f * (tx.reverse ? (1f - p) : p);
                float cx = width * 0.5f;
                float cy = height * 0.5f;
                if (tx.reverse) {
                    Path clip = new Path();
                    clip.setFillType(Path.FillType.EVEN_ODD);
                    clip.addRect(0, 0, width, height, Path.Direction.CW);
                    clip.addRect(cx - hw, cy - hh, cx + hw, cy + hh, Path.Direction.CW);
                    canvas.clipPath(clip);
                } else {
                    canvas.clipRect(cx - hw, cy - hh, cx + hw, cy + hh);
                }
                break;
            }
            case 7: {
                // Horizontal slide / push in.
                float offset = (tx.reverse ? -1f : 1f) * width * (1f - p);
                canvas.translate(offset, 0);
                break;
            }
            default: {
                // Smooth crossfade fallback for remaining wipe IDs.
                canvas.restoreToCount(save);
                save = canvas.saveLayerAlpha(0, 0, width, height, Math.round(p * 255f));
                alphaLayer = true;
                break;
            }
        }
        for (int i = split; i < stage.pictures.size(); i++) {
            drawPicture(canvas, stage.pictures.get(i), stagePaint);
        }
        if (alphaLayer || save != -1) canvas.restoreToCount(save);
    }

    private static void drawStage(Canvas canvas, Content stage, Paint stagePaint, float menuScroll,
            long elapsedMs) {
        drawStage(canvas, stage, stagePaint, menuScroll, elapsedMs, true);
    }

    private static void drawStage(Canvas canvas, Content stage, Paint stagePaint, float menuScroll,
            long elapsedMs, boolean screenEffects) {
        if (stage.base != null) {
            stagePaint.setColor(Color.WHITE);
            stagePaint.setAlpha(255);
            canvas.drawBitmap(stage.base, null, stage.baseArea, stagePaint);
        }
        if (stage.transition != null && screenEffects) {
            drawTransitionPictures(canvas, stage, stagePaint);
        } else {
            int start = stage.transition != null
                    ? Math.max(0, Math.min(stage.pictures.size(), stage.transition.splitIndex))
                    : 0;
            for (int i = start; i < stage.pictures.size(); i++) {
                Picture picture = stage.pictures.get(i);
                if (picture.effect != null && !screenEffects) continue;
                drawPicture(canvas, picture, stagePaint);
            }
        }
        stagePaint.setAlpha(255);
        for (StageText message : stage.messages) message.draw(canvas, stagePaint, elapsedMs);
        if (stage.menu != null) stage.menu.draw(canvas, stagePaint, menuScroll);
    }

    /** Renders any decoded stage content at the requested {@code SaveScreen} dimensions. */
    static Bitmap renderStage(Content source, int width, int height) {
        if (source == null) return null;
        int[] target = VirtualAssets.scaledDimensions(source.width, source.height, width, height);
        if (target == null) return null;
        Bitmap bitmap = Bitmap.createBitmap(target[0], target[1], Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bitmap);
        canvas.drawColor(Color.BLACK);
        canvas.scale((float) target[0] / source.width, (float) target[1] / source.height);
        drawStage(canvas, source, new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG), 0,
                Long.MAX_VALUE);
        return bitmap;
    }

    /**
     * Renders a save screenshot for {@code SaveScreen}.
     *
     * <p>The most recent normal gameplay frame is used when one exists (unless capturing the
     * current/back stage): save screens re-enter their own menus (memo dialog, slot list) and
     * capturing the immediately previous stage would duplicate that menu into the next screenshot.
     * Only the composited game canvas is drawn (no letterbox bars, menu chrome or focus indicator);
     * width or height of 0 preserves aspect ratio when the other is specified, or keeps original
     * dimensions when both are 0.
     */
    Bitmap capture(int width, int height, boolean back) {
        Content source = back
                ? (content != null ? content : gameplaySnapshot)
                : (gameplaySnapshot != null ? gameplaySnapshot : content);
        return renderStage(source, width, height);
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        if (!isEnabled()) return false;
        if (handleSliderTouch(event)) return true;
        return taps.onTouchEvent(event);
    }

    private boolean handleSliderTouch(MotionEvent event) {
        if (content == null || scale <= 0 || content.sliders.length == 0) {
            activeSlider = null;
            return false;
        }
        float logicalX = (event.getX() - originX) / scale;
        float logicalY = (event.getY() - originY) / scale;
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN: {
                Slider hit = sliderAt(logicalX, logicalY);
                if (hit == null) return false;
                activeSlider = hit;
                activeSliderVersion = contentVersion;
                activeSliderValue = hit.valueAt(logicalX, logicalY);
                invalidate();
                return true;
            }
            case MotionEvent.ACTION_MOVE: {
                if (activeSlider == null || activeSliderVersion != contentVersion) return false;
                int next = activeSlider.valueAt(logicalX, logicalY);
                if (next != activeSliderValue) {
                    activeSliderValue = next;
                    invalidate();
                }
                return true;
            }
            case MotionEvent.ACTION_UP: {
                if (activeSlider == null || activeSliderVersion != contentVersion) {
                    activeSlider = null;
                    return false;
                }
                Slider slider = activeSlider;
                int finalValue = slider.valueAt(logicalX, logicalY);
                activeSlider = null;
                invalidate();
                if (slide != null) slide.onSlide(slider.name, finalValue);
                return true;
            }
            case MotionEvent.ACTION_CANCEL: {
                if (activeSlider == null) return false;
                activeSlider = null;
                invalidate();
                return true;
            }
            default:
                return activeSlider != null && activeSliderVersion == contentVersion;
        }
    }

    private Slider sliderAt(float logicalX, float logicalY) {
        for (int index = content.sliders.length - 1; index >= 0; index--) {
            if (content.sliders[index].contains(logicalX, logicalY, SLIDER_HIT_PADDING)) {
                return content.sliders[index];
            }
        }
        return null;
    }

    private int nodeAt(float x, float y) {
        if (content == null || scale <= 0) return NO_NODE;
        float logicalX = (x - originX) / scale;
        float logicalY = (y - originY) / scale;
        if (content.area.contains(logicalX, logicalY)) {
            for (int index = content.choices.length - 1; index >= 0; index--) {
                RectF bounds = content.choiceBounds(index, scroll, true);
                if (bounds != null && bounds.contains(logicalX, logicalY)) return FIRST_CHOICE + index;
            }
            if (!canAdvance && content.dialogueBounds.contains(logicalX, logicalY)) return DIALOGUE;
        }
        return canAdvance && x >= 0 && y >= 0 && x < getWidth() && y < getHeight() ? DIALOGUE : NO_NODE;
    }

    private boolean actionable(int id) {
        return isEnabled() && content != null && (id == DIALOGUE && canAdvance
                || id >= FIRST_CHOICE && id - FIRST_CHOICE < content.choices.length);
    }

    private boolean activate(int id) {
        if (!actionable(id)) return false;
        sendNodeEvent(id, AccessibilityEvent.TYPE_VIEW_CLICKED);
        choose.accept(id == DIALOGUE ? -1 : id - FIRST_CHOICE);
        return true;
    }

    private boolean scrollTo(float requested) {
        if (content == null || content.menu == null) return false;
        float next = Math.max(0, Math.min(content.menu.maxScroll, requested));
        if (next == scroll) return false;
        scroll = next;
        invalidate();
        sendNodeEvent(AccessibilityNodeProvider.HOST_VIEW_ID, AccessibilityEvent.TYPE_VIEW_SCROLLED);
        notifyContentChanged(AccessibilityNodeProvider.HOST_VIEW_ID, AccessibilityEvent.CONTENT_CHANGE_TYPE_SUBTREE);
        return true;
    }

    private boolean reveal(int id) {
        return content != null && content.menu != null && id >= FIRST_CHOICE
                && scrollTo(content.menu.reveal(id - FIRST_CHOICE, scroll));
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction, Rect previous) {
        super.onFocusChanged(gainFocus, direction, previous);
        if (!gainFocus || content == null) {
            focusKeyboard(NO_NODE);
        } else if (canAdvance) {
            focusKeyboard(DIALOGUE);
        } else if (content.choices.length > 0) {
            focusKeyboard(FIRST_CHOICE + (direction == FOCUS_BACKWARD ? content.choices.length - 1 : 0));
        }
    }

    private boolean focusKeyboard(int id) {
        if (keyboardFocus == id) return false;
        keyboardFocus = id;
        if (id != NO_NODE) {
            reveal(id);
            sendNodeEvent(id, AccessibilityEvent.TYPE_VIEW_FOCUSED);
        }
        invalidate();
        return true;
    }

    private static boolean confirmKey(int code) {
        return code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER
                || code == KeyEvent.KEYCODE_DPAD_CENTER || code == KeyEvent.KEYCODE_SPACE;
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        if (!isEnabled() || content == null) return super.onKeyDown(code, event);
        if (confirmKey(code) && actionable(keyboardFocus)) {
            if (event.getRepeatCount() == 0) {
                keyVersion = contentVersion;
                keyNode = keyboardFocus;
            }
            return true;
        }
        if (content.choices.length > 0) {
            int next = nextChoice(code, event);
            if (next != NO_NODE && focusKeyboard(next)) return true;
        }
        return super.onKeyDown(code, event);
    }

    @Override
    public boolean onKeyUp(int code, KeyEvent event) {
        if (confirmKey(code) && keyNode != NO_NODE) {
            int node = keyNode;
            keyNode = NO_NODE;
            if (keyVersion == contentVersion && node == keyboardFocus && !event.isCanceled()) activate(node);
            return true;
        }
        return super.onKeyUp(code, event);
    }

    private int nextChoice(int code, KeyEvent event) {
        int current = keyboardFocus - FIRST_CHOICE;
        if (code == KeyEvent.KEYCODE_TAB && (event.hasNoModifiers() || event.hasModifiers(KeyEvent.META_SHIFT_ON))) {
            int next = current + (event.isShiftPressed() ? -1 : 1);
            return next >= 0 && next < content.choices.length ? FIRST_CHOICE + next : NO_NODE;
        }
        RectF start = content.choiceBounds(current, scroll, false);
        if (start == null) return NO_NODE;

        int selected = NO_NODE;
        double best = Double.POSITIVE_INFINITY;
        for (int index = 0; index < content.choices.length; index++) {
            if (index == current) continue;
            RectF candidate = content.choiceBounds(index, scroll, false);
            if (candidate == null) continue;
            float dx = candidate.centerX() - start.centerX();
            float dy = candidate.centerY() - start.centerY();
            float primary;
            float cross;
            switch (code) {
                case KeyEvent.KEYCODE_DPAD_LEFT:
                    primary = -dx;
                    cross = dy;
                    break;
                case KeyEvent.KEYCODE_DPAD_RIGHT:
                    primary = dx;
                    cross = dy;
                    break;
                case KeyEvent.KEYCODE_DPAD_UP:
                    primary = -dy;
                    cross = dx;
                    break;
                case KeyEvent.KEYCODE_DPAD_DOWN:
                    primary = dy;
                    cross = dx;
                    break;
                default:
                    return NO_NODE;
            }
            if (primary <= 0) continue;
            double score = primary * primary + 9.0 * cross * cross;
            if (score < best) {
                best = score;
                selected = FIRST_CHOICE + index;
            }
        }
        return selected;
    }

    @Override
    public AccessibilityNodeProvider getAccessibilityNodeProvider() {
        return nodes;
    }

    @Override
    public boolean dispatchHoverEvent(MotionEvent event) {
        if (!accessibilityManager.isEnabled() || !accessibilityManager.isTouchExplorationEnabled()) {
            return super.dispatchHoverEvent(event);
        }
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_HOVER_ENTER:
            case MotionEvent.ACTION_HOVER_MOVE:
                int previous = hovered;
                hovered = nodeAt(event.getX(), event.getY());
                if (hovered == DIALOGUE && !nodeBounds(DIALOGUE).contains((int) event.getX(), (int) event.getY())) {
                    hovered = NO_NODE;
                }
                if (hovered != previous) {
                    if (hovered != NO_NODE) sendNodeEvent(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_ENTER);
                    if (previous != NO_NODE) sendNodeEvent(previous, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
                }
                return hovered != NO_NODE;
            case MotionEvent.ACTION_HOVER_EXIT:
                if (hovered == NO_NODE) return false;
                sendNodeEvent(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
                hovered = NO_NODE;
                return true;
            default:
                return super.dispatchHoverEvent(event);
        }
    }

    private Rect nodeBounds(int id) {
        if (content == null || scale <= 0) return new Rect();
        RectF logical = id == DIALOGUE ? new RectF(content.dialogueBounds)
                : content.choiceBounds(id - FIRST_CHOICE, scroll, true);
        if (id == DIALOGUE && canAdvance && logical.isEmpty()) logical.set(content.area);
        if (logical == null || !logical.intersect(content.area)) return new Rect();
        return new Rect((int) Math.floor(originX + logical.left * scale),
                (int) Math.floor(originY + logical.top * scale),
                (int) Math.ceil(originX + logical.right * scale),
                (int) Math.ceil(originY + logical.bottom * scale));
    }

    private boolean nodeExists(int id) {
        return content != null && (id == DIALOGUE && (canAdvance || !content.dialogue.isEmpty())
                || id >= FIRST_CHOICE && id - FIRST_CHOICE < content.choices.length);
    }

    private CharSequence nodeLabel(int id) {
        if (id == DIALOGUE) {
            return content.dialogue.isEmpty() ? getContext().getText(R.string.continue_game) : content.dialogue;
        }
        return content.choices[id - FIRST_CHOICE];
    }

    private String nodeClass(int id) {
        return id == DIALOGUE && !canAdvance ? "android.widget.TextView" : "android.widget.Button";
    }

    private void notifyContentChanged(int id, int change) {
        if (!accessibilityManager.isEnabled() || getParent() == null) return;
        AccessibilityEvent event = AccessibilityEvent.obtain(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED);
        event.setContentChangeTypes(change);
        dispatchNodeEvent(id, event);
    }

    private void sendNodeEvent(int id, int type) {
        if (!accessibilityManager.isEnabled() || getParent() == null) return;
        dispatchNodeEvent(id, AccessibilityEvent.obtain(type));
    }

    private void dispatchNodeEvent(int id, AccessibilityEvent event) {
        ViewParent parent = getParent();
        event.setSource(this, id);
        event.setPackageName(getContext().getPackageName());
        event.setEnabled(isEnabled());
        if (nodeExists(id)) {
            event.setClassName(nodeClass(id));
            event.getText().add(nodeLabel(id));
        } else {
            event.setClassName(getAccessibilityClassName());
            if (content != null && content.menu != null) {
                event.setScrollable(content.menu.maxScroll > 0);
                event.setScrollY(Math.round(scroll));
                event.setMaxScrollY(Math.round(content.menu.maxScroll));
            }
        }
        parent.requestSendAccessibilityEvent(this, event);
    }

    private final class StageNodes extends AccessibilityNodeProvider {
        @Override
        public AccessibilityNodeInfo createAccessibilityNodeInfo(int id) {
            if (id == HOST_VIEW_ID) {
                AccessibilityNodeInfo root = AccessibilityNodeInfo.obtain(StageView.this);
                onInitializeAccessibilityNodeInfo(root);
                root.setFocusable(false);
                if (content != null) {
                    if (nodeExists(DIALOGUE)) root.addChild(StageView.this, DIALOGUE);
                    for (int index = 0; index < content.choices.length; index++) {
                        root.addChild(StageView.this, FIRST_CHOICE + index);
                    }
                    if (isEnabled() && content.menu != null && content.menu.maxScroll > 0) {
                        root.setScrollable(true);
                        if (scroll > 0) root.addAction(AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD);
                        if (scroll < content.menu.maxScroll) root.addAction(AccessibilityNodeInfo.ACTION_SCROLL_FORWARD);
                    }
                }
                return root;
            }
            if (!nodeExists(id)) return null;
            AccessibilityNodeInfo node = AccessibilityNodeInfo.obtain(StageView.this, id);
            node.setParent(StageView.this);
            node.setPackageName(getContext().getPackageName());
            node.setClassName(nodeClass(id));
            node.setText(nodeLabel(id));
            node.setEnabled(id == DIALOGUE && !canAdvance || StageView.this.isEnabled());
            boolean active = actionable(id);
            node.setClickable(active);
            node.setFocusable(active);
            node.setFocused(keyboardFocus == id);
            node.setAccessibilityFocused(accessibilityFocus == id);
            node.addAction(accessibilityFocus == id ? AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS
                    : AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS);
            if (active) {
                node.addAction(keyboardFocus == id ? AccessibilityNodeInfo.ACTION_CLEAR_FOCUS
                        : AccessibilityNodeInfo.ACTION_FOCUS);
                if (id == DIALOGUE) {
                    node.addAction(new AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,
                            getContext().getText(R.string.continue_game)));
                } else {
                    node.addAction(AccessibilityNodeInfo.ACTION_CLICK);
                }
            }
            Rect bounds = nodeBounds(id);
            node.setBoundsInParent(bounds);
            Rect visible = new Rect();
            boolean shown = getLocalVisibleRect(visible) && visible.intersect(bounds);
            node.setVisibleToUser(shown && isShown());
            int[] location = new int[2];
            getLocationOnScreen(location);
            if (shown) bounds.set(visible);
            bounds.offset(location[0], location[1]);
            node.setBoundsInScreen(bounds);
            if (id >= FIRST_CHOICE && content.menu != null) {
                node.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_ON_SCREEN);
            }
            return node;
        }

        @Override
        public boolean performAction(int id, int action, Bundle arguments) {
            if (id == HOST_VIEW_ID) {
                if (isEnabled() && content != null && content.menu != null) {
                    float page = content.menu.pageHeight();
                    if (action == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD) return scrollTo(scroll + page);
                    if (action == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD) return scrollTo(scroll - page);
                }
                return StageView.this.performAccessibilityAction(action, arguments);
            }
            if (!nodeExists(id)) return false;
            if (action == AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_ON_SCREEN.getId()) return reveal(id);
            switch (action) {
                case AccessibilityNodeInfo.ACTION_CLICK:
                    return activate(id);
                case AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS:
                    if (accessibilityFocus == id || !accessibilityManager.isEnabled()) return false;
                    if (accessibilityFocus != NO_NODE) {
                        sendNodeEvent(accessibilityFocus, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
                    }
                    reveal(id);
                    accessibilityFocus = id;
                    sendNodeEvent(id, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED);
                    return true;
                case AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS:
                    if (accessibilityFocus != id) return false;
                    accessibilityFocus = NO_NODE;
                    sendNodeEvent(id, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
                    return true;
                case AccessibilityNodeInfo.ACTION_FOCUS:
                    if (!actionable(id) || keyboardFocus == id) return false;
                    if (!hasFocus() && !requestFocus()) return false;
                    focusKeyboard(id);
                    return true;
                case AccessibilityNodeInfo.ACTION_CLEAR_FOCUS:
                    return keyboardFocus == id && focusKeyboard(NO_NODE);
                default:
                    return false;
            }
        }

        @Override
        public AccessibilityNodeInfo findFocus(int focus) {
            int id = focus == AccessibilityNodeInfo.FOCUS_ACCESSIBILITY ? accessibilityFocus : keyboardFocus;
            return id == NO_NODE ? null : createAccessibilityNodeInfo(id);
        }
    }

    static final class Content {
        private static final int FRAME_LIMIT = 16;
        private static final int FRAME_MS = 100;

        final Bitmap base;
        final RectF baseArea;
        final List<Picture> pictures;
        final boolean animatedNonEffect;
        final boolean animatedEffect;
        final int width;
        final int height;
        final boolean missingBackground;
        final RectF area;
        final List<StageText> messages;
        final String dialogue;
        final RectF dialogueBounds;
        final String[] choices;
        final RectF[] imageBounds;
        final StageText.Menu menu;
        final Slider[] sliders;
        final TransitionSpec transition;
        final long typewriterDurationMs;

        Content(Artwork background, List<Picture> pictures, int width, int height,
                boolean missingBackground, JSONObject scene, String[] choices, RectF[] imageBounds,
                StageText.ImageLoader inlineLoader, TransitionSpec transition) {
            base = background == null ? null : background.bitmap;
            baseArea = background == null ? null
                    : new RectF(0, 0, background.width, background.height);
            this.pictures = pictures;
            this.transition = transition;
            boolean nonEffectAnim = false;
            boolean effectAnim = false;
            for (Picture picture : pictures) {
                if (picture.animated()) {
                    if (picture.effect != null) effectAnim = true;
                    else nonEffectAnim = true;
                }
            }
            animatedNonEffect = nonEffectAnim;
            animatedEffect = effectAnim;
            this.width = width;
            this.height = height;
            this.missingBackground = missingBackground;
            this.choices = choices;
            this.imageBounds = imageBounds;
            area = new RectF(0, 0, width, height);
            messages = StageText.messages(scene, width, height, inlineLoader);
            dialogueBounds = StageText.messageBounds(messages);
            long maxTypewriter = 0;
            StringBuilder text = new StringBuilder();
            for (StageText message : messages) {
                if (message.typewriterDurationMs > maxTypewriter) {
                    maxTypewriter = message.typewriterDurationMs;
                }
                if (message.text.isEmpty()) continue;
                if (text.length() != 0) text.append('\n');
                text.append(message.text);
            }
            typewriterDurationMs = maxTypewriter;
            dialogue = text.toString();
            menu = StageText.Menu.load(scene.optJSONObject("choice_menu"), choices, imageBounds, dialogueBounds,
                    width, height);
            sliders = Slider.loadAll(scene.optJSONArray("sliders"));
        }

        boolean animated(boolean screenEffects) {
            return animatedNonEffect || (screenEffects && animatedEffect);
        }

        int linkAt(float logicalX, float logicalY) {
            for (int index = messages.size() - 1; index >= 0; index--) {
                int hit = messages.get(index).linkAt(logicalX, logicalY);
                if (hit >= 0) return hit;
            }
            return -1;
        }

        static final class TransitionSpec {
            final int wipe;
            final int progressMilli;
            final boolean reverse;
            final int param0;
            final int param1;
            final int splitIndex;
            final Bitmap maskAlpha;

            TransitionSpec(int wipe, int progressMilli, boolean reverse, int param0, int param1,
                    int splitIndex, Bitmap maskAlpha) {
                this.wipe = wipe;
                this.progressMilli = progressMilli;
                this.reverse = reverse;
                this.param0 = param0;
                this.param1 = param1;
                this.splitIndex = splitIndex;
                this.maskAlpha = maskAlpha;
            }

            static TransitionSpec load(byte[] folder, JSONObject tx, AssetCache cache) {
                if (tx == null) return null;
                int wipe = tx.optInt("wipe", 1);
                int progress = Math.max(0, Math.min(1000, tx.optInt("progress_milli", 0)));
                boolean reverse = tx.optBoolean("reverse", false);
                JSONArray params = tx.optJSONArray("params");
                int p0 = params != null && params.length() > 0 ? params.optInt(0, 0) : 0;
                int p1 = params != null && params.length() > 1 ? params.optInt(1, 0) : 0;
                int split = Math.max(0, tx.optInt("split_index", 0));
                String maskPath = tx.isNull("mask_source") ? null : tx.optString("mask_source", null);
                Bitmap maskAlpha = null;
                if (maskPath != null && !maskPath.isEmpty()) {
                    Artwork maskArt = loadArtwork(folder, maskPath, 0, cache);
                    if (maskArt != null && maskArt.bitmap != null) {
                        maskAlpha = buildMaskAlpha(maskArt.bitmap, progress / 1000f, reverse);
                    }
                }
                return new TransitionSpec(wipe, progress, reverse, p0, p1, split, maskAlpha);
            }

            private static Bitmap buildMaskAlpha(Bitmap rule, float progress, boolean reverse) {
                int w = rule.getWidth();
                int h = rule.getHeight();
                if (w <= 0 || h <= 0) return null;
                int[] pixels = new int[w * h];
                rule.getPixels(pixels, 0, w, 0, 0, w, h);
                int[] out = new int[w * h];
                float feather = 32f;
                float threshold = progress * (255f + feather);
                for (int i = 0; i < pixels.length; i++) {
                    int px = pixels[i];
                    int lum = (((px >> 16) & 0xff) * 77 + ((px >> 8) & 0xff) * 150
                            + (px & 0xff) * 29) >> 8;
                    int value = reverse ? (255 - lum) : lum;
                    int alpha = Math.max(0, Math.min(255, Math.round((threshold - value) * (255f / feather))));
                    out[i] = alpha << 24;
                }
                return Bitmap.createBitmap(out, w, h, Bitmap.Config.ARGB_8888);
            }
        }

        RectF choiceBounds(int index, float scroll, boolean visibleOnly) {
            if (index < 0 || index >= choices.length) return null;
            if (imageBounds[index] != null) return new RectF(imageBounds[index]);
            return menu == null ? null : menu.bounds(index, scroll, visibleOnly);
        }

        static Content load(byte[] folder, JSONObject scene, String background, int canvasWidth,
                int canvasHeight, int options, AssetCache cache) {
            Artwork base = background == null ? null : loadArtwork(folder, background, 0, cache);
            boolean missingBackground = background != null && base == null;
            List<Picture> pictures = new ArrayList<>();
            addPictures(folder, scene.optJSONArray("image_layers"), pictures, cache, 0);
            int layers = pictures.size();
            addPictures(folder, options == 0 ? null : scene.optJSONArray("choice_images"), pictures, cache, options);
            Picture first = layers == 0 ? null : pictures.get(0);
            int width = canvasWidth > 0 ? canvasWidth
                    : base != null ? base.width : first == null ? 640 : (int) first.area.width();
            int height = canvasHeight > 0 ? canvasHeight
                    : base != null ? base.height : first == null ? 480 : (int) first.area.height();
            RectF[] bounds = new RectF[options];
            String[] labels = new String[options];
            JSONArray items = scene.optJSONArray("choices");
            for (int index = 0; index < options; index++) {
                labels[index] = items == null ? "" : items.optString(index);
            }
            // Choice images are hit-tested by their on-canvas rectangle. Without this
            // the text fallback menu would be built on top of the image buttons.
            for (Picture picture : pictures) {
                if (picture.index < 0 || picture.index >= options) continue;
                RectF visible = new RectF(picture.area);
                if (!visible.intersect(0, 0, width, height)) continue;
                if (picture.clip != null) visible.intersect(picture.clip);
                if (!visible.isEmpty()) bounds[picture.index] = visible;
            }
            StageText.ImageLoader inlineLoader = source -> {
                Artwork art = loadArtwork(folder, source, 0, cache);
                return art == null ? null : art.bitmap;
            };
            TransitionSpec transition = TransitionSpec.load(folder, scene.optJSONObject("transition"), cache);
            return new Content(base, pictures, width, height, missingBackground, scene, labels, bounds,
                    inlineLoader, transition);
        }

        private static RectF clipRect(JSONObject item) {
            JSONArray clip = item.optJSONArray("clip");
            if (clip == null || clip.length() < 4) return null;
            float left = clip.optInt(0), top = clip.optInt(1);
            float width = clip.optInt(2), height = clip.optInt(3);
            if (width <= 0 || height <= 0) return null;
            return new RectF(left, top, left + width, top + height);
        }

        private static void addPictures(byte[] folder, JSONArray items, List<Picture> images,
                AssetCache cache, int options) {
            if (items == null) {
                return;
            }
            for (int i = 0; i < items.length(); i++) {
                JSONObject item = items.optJSONObject(i);
                if (item == null) continue;
                int left = item.optInt("left", 0);
                int top = item.optInt("top", 0);
                int opacity = Math.max(0, Math.min(255, item.optInt("opacity", 255)));
                RectF clip = clipRect(item);
                if (item.has("effect")) {
                    String type = item.optString("effect", "particle");
                    int width = item.optInt("width", 0);
                    int height = item.optInt("height", 0);
                    if (width > 0 && height > 0 && opacity > 0) {
                        Bitmap sprite = null;
                        if (!item.isNull("source")) {
                            String member = item.optString("source", "");
                            if (!member.isEmpty()) {
                                Artwork art = loadArtwork(folder, member, 0, cache);
                                if (art != null) sprite = art.bitmap;
                            }
                        }
                        int fxColor = item.has("color_rgb")
                                ? (Color.BLACK | (item.optInt("color_rgb") & 0x00ffffff)) : 0;
                        EffectSpec spec = new EffectSpec(
                                type,
                                fxColor,
                                item.optInt("count", 0),
                                item.optInt("power", 0),
                                item.optInt("angle", 0),
                                item.optInt("amp", 0),
                                item.optInt("wavelen", 0),
                                item.optInt("scroll_x", 0),
                                item.optInt("scroll_y", 0),
                                item.optInt("motion", 0),
                                item.optBoolean("paused", false));
                        images.add(Picture.effect(sprite, left, top, width, height, opacity, clip, spec));
                    }
                } else if (item.has("fill_rgb")) {
                    int width = item.optInt("width"), height = item.optInt("height");
                    if (width > 0 && height > 0 && opacity > 0) {
                        int color = Color.BLACK | (item.optInt("fill_rgb") & 0x00ffffff);
                        images.add(Picture.fill(left, top, width, height, color, opacity, clip));
                    }
                } else if (!item.isNull("source")) {
                    String member = item.optString("source");
                    boolean fixedFrame = item.has("frame");
                    int frames = fixedFrame ? 1
                            : Math.max(1, Math.min(FRAME_LIMIT, item.optInt("frames", 1)));
                    int selected = Math.max(0, item.optInt("frame", 0));
                    Artwork first = loadArtwork(folder, member, fixedFrame ? selected : 0, cache);
                    if (first == null || opacity <= 0) continue;
                    Bitmap[] bitmaps = new Bitmap[frames];
                    bitmaps[0] = first.bitmap;
                    boolean complete = true;
                    for (int frame = 1; frame < frames; frame++) {
                        Artwork next = loadArtwork(folder, member, frame, cache);
                        if (next == null) {
                            complete = false;
                            break;
                        }
                        bitmaps[frame] = next.bitmap;
                    }
                    if (!complete) {
                        // A missing animation frame falls back to frame 0 (static).
                        bitmaps = new Bitmap[] {bitmaps[0]};
                        frames = 1;
                    }
                    int index = item.optInt("index", -1);
                    images.add(new Picture(bitmaps, left, top, first.width, first.height,
                            index >= 0 && index < options ? index : -1, Color.WHITE, opacity, clip,
                            fixedFrame ? 0 : Math.min(selected, frames - 1)));
                }
            }
        }
    }

    private static final class Slider {
        final String name;
        final RectF bounds;
        final boolean vertical;
        final int min;
        final int max;
        final int value;
        final int barSize;

        Slider(String name, float left, float top, float width, float height,
                boolean vertical, int min, int max, int value, int barSize) {
            this.name = name;
            this.bounds = new RectF(left, top, left + width, top + height);
            this.vertical = vertical;
            this.min = min;
            this.max = max;
            this.value = value;
            this.barSize = Math.max(1, barSize);
        }

        static Slider[] loadAll(JSONArray items) {
            if (items == null || items.length() == 0) return new Slider[0];
            List<Slider> result = new ArrayList<>(items.length());
            for (int index = 0; index < items.length(); index++) {
                JSONObject item = items.optJSONObject(index);
                if (item == null) continue;
                String name = item.optString("name");
                int width = item.optInt("width", 0);
                int height = item.optInt("height", 0);
                int min = item.optInt("min", 0);
                int max = item.optInt("max", 100);
                if (name.isEmpty() || width <= 0 || height <= 0 || max <= min) continue;
                result.add(new Slider(
                        name,
                        item.optInt("left", 0),
                        item.optInt("top", 0),
                        width,
                        height,
                        item.optBoolean("vertical", false),
                        min,
                        max,
                        item.optInt("value", min),
                        item.optInt("bar_size", 16)));
            }
            return result.toArray(new Slider[0]);
        }

        boolean contains(float x, float y, float padding) {
            return x >= bounds.left - padding && x <= bounds.right + padding
                    && y >= bounds.top - padding && y <= bounds.bottom + padding;
        }

        int valueAt(float x, float y) {
            if (max <= min) return min;
            float span = vertical
                    ? Math.max(1f, bounds.height() - barSize)
                    : Math.max(1f, bounds.width() - barSize);
            float offset = vertical
                    ? (y - bounds.top - barSize / 2f)
                    : (x - bounds.left - barSize / 2f);
            float fraction = Math.max(0f, Math.min(1f, offset / span));
            return min + Math.round(fraction * (max - min));
        }

        RectF thumbRect(int current) {
            float fraction = max <= min ? 0f
                    : Math.max(0f, Math.min(1f, (float) (current - min) / (max - min)));
            if (vertical) {
                float thumbHeight = Math.min(barSize, bounds.height());
                float top = bounds.top + Math.max(0f, bounds.height() - thumbHeight) * fraction;
                return new RectF(bounds.left, top, bounds.right, top + thumbHeight);
            }
            float thumbWidth = Math.min(barSize, bounds.width());
            float left = bounds.left + Math.max(0f, bounds.width() - thumbWidth) * fraction;
            return new RectF(left, bounds.top, left + thumbWidth, bounds.bottom);
        }
    }

    private static final class EffectSpec {
        final String type;
        final int color;
        final int count;
        final int power;
        final int angle;
        final int amp;
        final int wavelen;
        final int scrollX;
        final int scrollY;
        final int motion;
        final boolean paused;

        EffectSpec(String type, int color, int count, int power, int angle, int amp, int wavelen,
                int scrollX, int scrollY, int motion, boolean paused) {
            this.type = type;
            this.color = color;
            this.count = count;
            this.power = power;
            this.angle = angle;
            this.amp = amp;
            this.wavelen = wavelen;
            this.scrollX = scrollX;
            this.scrollY = scrollY;
            this.motion = motion;
            this.paused = paused;
        }
    }

    private static final class Picture {
        final Bitmap[] frames;
        final RectF area;
        final int index;
        final int color;
        final int opacity;
        final RectF clip;
        final int selected;
        final EffectSpec effect;

        Picture(Bitmap[] frames, int left, int top, int width, int height, int index, int color,
                int opacity, RectF clip, int selected) {
            this(frames, left, top, width, height, index, color, opacity, clip, selected, null);
        }

        Picture(Bitmap[] frames, int left, int top, int width, int height, int index, int color,
                int opacity, RectF clip, int selected, EffectSpec effect) {
            this.frames = frames;
            this.area = new RectF(left, top, (float) left + width, (float) top + height);
            this.index = index;
            this.color = color;
            this.opacity = opacity;
            this.clip = clip;
            this.selected = selected;
            this.effect = effect;
        }

        static Picture fill(int left, int top, int width, int height, int color, int opacity,
                RectF clip) {
            return new Picture(new Bitmap[] {null}, left, top, width, height, -1, color, opacity,
                    clip, 0, null);
        }

        static Picture effect(Bitmap sprite, int left, int top, int width, int height, int opacity,
                RectF clip, EffectSpec effect) {
            return new Picture(new Bitmap[] {sprite}, left, top, width, height, -1, Color.WHITE,
                    opacity, clip, 0, effect);
        }

        boolean animated() {
            return frames.length > 1 || (effect != null && !effect.paused);
        }

        Bitmap frame() {
            if (frames.length == 1) return frames[0];
            long tick = SystemClock.uptimeMillis() / Content.FRAME_MS;
            return frames[(int) (tick % frames.length)];
        }
    }

    // Scenes from the same archive revision reuse decoded images.
    static final class AssetCache extends LruCache<String, Artwork> {
        AssetCache() {
            super(12 * 1024 * 1024);
        }
        @Override protected int sizeOf(String path, Artwork art) {
            return art.bitmap.getAllocationByteCount();
        }
    }

    private static final class Artwork {
        final Bitmap bitmap;
        final int width;
        final int height;

        Artwork(Bitmap bitmap, int width, int height) {
            this.bitmap = bitmap;
            this.width = width;
            this.height = height;
        }
    }

    private static Artwork loadArtwork(byte[] folder, String member, int frame, AssetCache cache) {
        // SaveScreen/CopyFile names are served from the virtual store, never the archive.
        // They are not cached: the same name can be recaptured later in the session.
        if (VirtualAssets.isVirtual(member)) {
            Artwork virtual = virtualArtwork(VirtualAssets.get(member));
            if (virtual != null) return virtual;
            String fallback = VirtualAssets.archiveFallback(member);
            if (fallback != null) return loadArtwork(folder, fallback, frame, cache);
            Log.w(TAG, "Virtual artwork is unavailable: " + member);
            return null;
        }
        String cacheKey = (member + "#" + frame).toLowerCase(Locale.ROOT);
        Artwork cached = cache.get(cacheKey);
        if (cached != null) return cached;
        byte[] path = member.getBytes(StandardCharsets.UTF_8);
        String key = member.toLowerCase(Locale.ROOT);
        Artwork artwork = null;
        try {
            artwork = key.endsWith(".gal") || key.endsWith(".lcm")
                    ? decodePixels(NativeScene.pixels(folder, path, frame))
                    : decodeImage(NativeScene.asset(folder, path));
        } catch (IllegalArgumentException error) {
            Log.w(TAG, "Unable to decode artwork " + member, error);
        }
        if (artwork == null) {
            // Screenshots saved under a plain (disk) name are only reachable here.
            artwork = virtualArtwork(VirtualAssets.get(member));
        }
        if (artwork != null) cache.put(cacheKey, artwork);
        return artwork;
    }

    private static Artwork virtualArtwork(Bitmap bitmap) {
        return bitmap == null ? null : new Artwork(bitmap, bitmap.getWidth(), bitmap.getHeight());
    }

    private static int sampleSize(int width, int height) {
        int sample = 1;
        int edge = Math.max(width, height);
        while (edge / sample > ART_MAX_EDGE) {
            sample *= 2;
        }
        return sample;
    }

    private static Artwork decodePixels(int[] data) {
        if (data == null || data.length < 2) {
            return null;
        }
        int width = data[0];
        int height = data[1];
        if (width <= 0 || height <= 0 || (long) width * height != data.length - 2L) {
            return null;
        }
        int sample = sampleSize(width, height);
        Bitmap bitmap;
        if (sample == 1) {
            bitmap = Bitmap.createBitmap(data, 2, width, width, height, Bitmap.Config.ARGB_8888);
        } else {
            int sampledWidth = (width - 1) / sample + 1;
            int sampledHeight = (height - 1) / sample + 1;
            int[] pixels = new int[sampledWidth * sampledHeight];
            for (int y = 0; y < sampledHeight; y++) {
                for (int x = 0; x < sampledWidth; x++) {
                    pixels[y * sampledWidth + x] = data[2 + y * sample * width + x * sample];
                }
            }
            bitmap = Bitmap.createBitmap(pixels, sampledWidth, sampledHeight, Bitmap.Config.ARGB_8888);
        }
        return new Artwork(bitmap, width, height);
    }

    private static Artwork decodeImage(byte[] encoded) {
        if (encoded == null || encoded.length == 0) {
            return null;
        }
        BitmapFactory.Options options = new BitmapFactory.Options();
        options.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(encoded, 0, encoded.length, options);
        int width = options.outWidth;
        int height = options.outHeight;
        if (width <= 0 || height <= 0) {
            return null;
        }
        options.inSampleSize = sampleSize(width, height);
        options.inJustDecodeBounds = false;
        Bitmap bitmap = BitmapFactory.decodeByteArray(encoded, 0, encoded.length, options);
        return bitmap == null ? null : new Artwork(bitmap, width, height);
    }
}
