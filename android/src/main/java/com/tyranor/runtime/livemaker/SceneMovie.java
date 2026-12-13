package com.tyranor.runtime.livemaker;

import android.content.Context;
import android.graphics.SurfaceTexture;
import android.media.AudioAttributes;
import android.media.MediaDataSource;
import android.media.MediaPlayer;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.widget.FrameLayout;

import org.json.JSONArray;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.Objects;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;

/**
 * Plays active {@code Movie (0x0C)} layers inside a positioned {@link TextureView}
 * directly from the VF archive via {@link MediaDataSource}.
 */
final class SceneMovie implements TextureView.SurfaceTextureListener {
    private static final String TAG = "LiveMakerMovie";
    private static final AudioAttributes ATTRIBUTES = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_GAME)
            .build();

    private final TextureView view;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService loader = Executors.newSingleThreadExecutor();
    private final Runnable onFinished;

    private Surface surface;
    private MediaPlayer player;
    private Future<?> pendingRead;
    private long token;
    private boolean resumed;
    private boolean prepared;
    private boolean started;
    private boolean looping;
    private boolean pausedByScript;
    private float volume = 1f;
    private String activeKey;

    private float stageOriginX;
    private float stageOriginY;
    private float stageScale;
    private int movieLeft;
    private int movieTop;
    private int movieWidth;
    private int movieHeight;

    SceneMovie(Context context, Runnable onFinished) {
        this.onFinished = onFinished;
        this.view = new TextureView(context);
        this.view.setVisibility(View.GONE);
        this.view.setOpaque(false);
        this.view.setSurfaceTextureListener(this);
        this.view.setOnClickListener(clicked -> {
            if (activeKey != null && !looping && this.onFinished != null) {
                stop();
                this.onFinished.run();
            }
        });
    }

    View view() {
        return view;
    }

    void updateStageTransform(float originX, float originY, float scale) {
        stageOriginX = originX;
        stageOriginY = originY;
        stageScale = scale;
        applyBounds();
    }

    void show(byte[] folder, JSONObject frame) {
        JSONArray movies = frame == null ? null : frame.optJSONArray("movies");
        JSONObject spec = null;
        if (movies != null && movies.length() > 0) {
            spec = movies.optJSONObject(movies.length() - 1);
        }
        if (spec == null) {
            stop();
            return;
        }
        String name = spec.optString("name", "");
        String source = spec.optString("source", "");
        if (source.isEmpty()) {
            stop();
            return;
        }
        movieLeft = spec.optInt("left", 0);
        movieTop = spec.optInt("top", 0);
        movieWidth = Math.max(1, spec.optInt("width", 640));
        movieHeight = Math.max(1, spec.optInt("height", 480));
        looping = spec.optBoolean("looping", false);
        pausedByScript = spec.optBoolean("paused", false);
        volume = Math.max(0, Math.min(100, spec.optInt("volume", 100))) / 100f;
        int opacity = Math.max(0, Math.min(255, spec.optInt("opacity", 255)));
        view.setAlpha(opacity / 255f);
        view.setVisibility(View.VISIBLE);
        applyBounds();

        String key = name + "\0" + source;
        if (Objects.equals(activeKey, key) && (player != null || pendingRead != null)) {
            updatePlayback();
            return;
        }
        stopPlayerOnly();
        activeKey = key;
        long request = ++token;
        pendingRead = loader.submit(() -> {
            byte[] bytes = null;
            try {
                bytes = NativeScene.asset(folder, source.getBytes(StandardCharsets.UTF_8));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to read movie asset " + source, error);
            }
            byte[] data = bytes;
            main.post(() -> prepare(request, source, data));
        });
    }

    void setResumed(boolean value) {
        resumed = value;
        updatePlayback();
    }

    void stop() {
        token++;
        activeKey = null;
        stopPlayerOnly();
        view.setVisibility(View.GONE);
    }

    void close() {
        stop();
        if (surface != null) {
            surface.release();
            surface = null;
        }
        loader.shutdownNow();
    }

    private void stopPlayerOnly() {
        if (pendingRead != null) {
            pendingRead.cancel(true);
            pendingRead = null;
        }
        prepared = false;
        started = false;
        if (player != null) {
            try {
                player.release();
            } catch (RuntimeException ignored) {
            }
            player = null;
        }
    }

    private void prepare(long request, String source, byte[] data) {
        if (request != token) {
            return;
        }
        pendingRead = null;
        if (data == null || data.length == 0) {
            Log.w(TAG, "Missing movie asset " + source);
            finishIfOneShot();
            return;
        }
        try {
            MediaPlayer media = new MediaPlayer();
            player = media;
            media.setAudioAttributes(ATTRIBUTES);
            if (surface != null) {
                media.setSurface(surface);
            }
            media.setOnPreparedListener(ready -> {
                if (request != token || player != media) return;
                prepared = true;
                updatePlayback();
            });
            media.setOnCompletionListener(completed -> {
                if (request != token || player != media) return;
                if (!looping) {
                    finishIfOneShot();
                }
            });
            media.setOnErrorListener((failed, what, extra) -> {
                if (request != token || player != media) return true;
                Log.w(TAG, "Unsupported or failed movie " + source + " (" + what + ", " + extra + ")");
                finishIfOneShot();
                return true;
            });
            media.setDataSource(new MovieData(data));
            media.prepareAsync();
        } catch (Throwable error) {
            Log.w(TAG, "Unable to prepare movie " + source, error);
            finishIfOneShot();
        }
    }

    private void finishIfOneShot() {
        boolean notify = !looping && onFinished != null;
        stop();
        if (notify) {
            onFinished.run();
        }
    }

    private void updatePlayback() {
        if (!prepared || player == null) {
            return;
        }
        try {
            player.setLooping(looping);
            player.setVolume(volume, volume);
            boolean shouldPlay = resumed && !pausedByScript && surface != null;
            if (shouldPlay && !started) {
                player.start();
                started = true;
            } else if (!shouldPlay && started) {
                player.pause();
                started = false;
            }
        } catch (RuntimeException error) {
            Log.w(TAG, "Unable to update movie playback", error);
            stop();
        }
    }

    private void applyBounds() {
        if (view.getVisibility() != View.VISIBLE || stageScale <= 0f) {
            return;
        }
        int left = Math.round(stageOriginX + movieLeft * stageScale);
        int top = Math.round(stageOriginY + movieTop * stageScale);
        int width = Math.max(1, Math.round(movieWidth * stageScale));
        int height = Math.max(1, Math.round(movieHeight * stageScale));
        FrameLayout.LayoutParams params = (FrameLayout.LayoutParams) view.getLayoutParams();
        if (params == null) {
            params = new FrameLayout.LayoutParams(width, height, Gravity.TOP | Gravity.START);
        }
        if (params.width != width || params.height != height
                || params.leftMargin != left || params.topMargin != top) {
            params.width = width;
            params.height = height;
            params.gravity = Gravity.TOP | Gravity.START;
            params.leftMargin = left;
            params.topMargin = top;
            view.setLayoutParams(params);
        }
    }

    @Override
    public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
        if (surface != null) {
            surface.release();
        }
        surface = new Surface(texture);
        if (player != null) {
            try {
                player.setSurface(surface);
                updatePlayback();
            } catch (RuntimeException error) {
                Log.w(TAG, "Unable to attach movie surface", error);
                stop();
            }
        }
    }

    @Override
    public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {}

    @Override
    public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
        if (player != null) {
            try {
                if (started) {
                    player.pause();
                    started = false;
                }
                player.setSurface(null);
            } catch (RuntimeException ignored) {
            }
        }
        if (surface != null) {
            surface.release();
            surface = null;
        }
        return true;
    }

    @Override
    public void onSurfaceTextureUpdated(SurfaceTexture texture) {}

    private static final class MovieData extends MediaDataSource {
        private final byte[] data;

        MovieData(byte[] data) {
            this.data = data;
        }

        @Override
        public int readAt(long position, byte[] buffer, int offset, int size) {
            if (size == 0) return 0;
            if (position < 0 || position >= data.length) return -1;
            int count = Math.min(size, data.length - (int) position);
            System.arraycopy(data, (int) position, buffer, offset, count);
            return count;
        }

        @Override
        public long getSize() {
            return data.length;
        }

        @Override
        public void close() {}
    }
}
