package com.tyranor.next.livemaker;

import android.media.AudioAttributes;
import android.media.MediaDataSource;
import android.media.MediaPlayer;
import android.media.VolumeShaper;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;

/** Plays the script's audio channels independently of scene evaluation and rendering. */
final class SceneAudio {
    private static final String TAG = "LiveMakerAudio";
    private static final AudioAttributes ATTRIBUTES = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_GAME)
            .build();

    private final HandlerThread thread = new HandlerThread("LiveMakerAudio");
    private final Handler playerThread;
    private final ExecutorService assets = Executors.newSingleThreadExecutor();
    // The player looper owns the channels and serializes all MediaPlayer calls and callbacks.
    private final Map<String, Clip> channels = new HashMap<>();
    private boolean resumed;
    private boolean restoreNextFrame;
    private float bgmScale = 1f;
    private float seScale = 1f;
    private long audioSequence;
    private JSONArray waitingFor;
    private Runnable afterPlayback;

    SceneAudio() {
        thread.start();
        playerThread = new Handler(thread.getLooper());
    }

    void reset(boolean restore) {
        playerThread.post(() -> {
            clear();
            restoreNextFrame = restore;
            audioSequence = 0;
        });
    }

    void show(byte[] folder, JSONObject frame, Runnable onPlaybackComplete) {
        playerThread.post(() -> {
            waitingFor = null;
            afterPlayback = null;
            if (restoreNextFrame) {
                restoreNextFrame = false;
                JSONArray tracks = frame.optJSONArray("audio");
                for (int i = 0; tracks != null && i < tracks.length(); i++) {
                    JSONObject track = tracks.optJSONObject(i);
                    if (track != null && track.optBoolean("repeat")) {
                        play(folder, track.optString("channel"), track);
                    }
                }
            } else {
                JSONArray events = frame.optJSONArray("audio_events");
                for (int i = 0; events != null && i < events.length(); i++) {
                    JSONObject event = events.optJSONObject(i);
                    if (event != null && event.optLong("sequence") > audioSequence) {
                        apply(folder, event);
                        audioSequence = event.optLong("sequence");
                    }
                }
            }
            audioSequence = Math.max(audioSequence, frame.optLong("audio_sequence"));
            waitingFor = frame.optJSONArray("wait_audio");
            afterPlayback = onPlaybackComplete;
            checkWait();
        });
    }

    void setVolumeScales(float bgm, float se) {
        playerThread.post(() -> {
            bgmScale = Math.max(0f, Math.min(1f, bgm));
            seScale = Math.max(0f, Math.min(1f, se));
            for (Clip clip : new ArrayList<>(channels.values())) {
                updatePlayback(clip);
            }
        });
    }

    void setResumed(boolean value) {
        playerThread.post(() -> {
            resumed = value;
            for (Clip clip : new ArrayList<>(channels.values())) {
                updatePlayback(clip);
            }
        });
    }

    void close() {
        playerThread.post(() -> {
            clear();
            assets.shutdownNow();
            thread.quitSafely();
        });
    }

    private void apply(byte[] folder, JSONObject event) {
        String channel = event.optString("channel");
        switch (event.optString("op")) {
            case "play":
                play(folder, channel, event);
                break;
            case "stop":
                fadeOrStop(channel, event.optLong("fade_ms"));
                break;
            case "volume":
                Clip clip = channels.get(channel);
                if (clip != null) {
                    clip.volume = volume(event);
                    updatePlayback(clip);
                }
                break;
            case "repeat":
                Clip repeating = channels.get(channel);
                if (repeating != null) {
                    repeating.repeat = event.optBoolean("repeat");
                    updatePlayback(repeating);
                }
                break;
            default:
                break;
        }
    }

    private void play(byte[] folder, String channel, JSONObject event) {
        String source = event.optString("source");
        if (channel.isEmpty() || source.isEmpty()) {
            return;
        }
        stop(channel);
        Clip clip = new Clip(channel, source, event.optLong("id"),
                event.optBoolean("repeat"), volume(event));
        channels.put(channel, clip);
        clip.read = assets.submit(() -> {
            byte[] bytes = null;
            try {
                bytes = NativeScene.asset(folder, source.getBytes(StandardCharsets.UTF_8));
            } catch (RuntimeException | LinkageError failure) {
                Log.w(TAG, "Unable to read " + source, failure);
            }
            byte[] data = bytes;
            playerThread.post(() -> prepare(clip, data));
        });
    }

    private void prepare(Clip clip, byte[] data) {
        if (channels.get(clip.channel) != clip) {
            return;
        }
        clip.read = null;
        if (data == null || data.length == 0) {
            Log.w(TAG, "Missing audio asset " + clip.source);
            stop(clip.channel);
            return;
        }
        try {
            MediaPlayer player = new MediaPlayer();
            clip.player = player;
            player.setAudioAttributes(ATTRIBUTES);
            player.setOnPreparedListener(prepared -> {
                if (channels.get(clip.channel) == clip) {
                    clip.prepared = true;
                    updatePlayback(clip);
                }
            });
            player.setOnCompletionListener(completed -> {
                if (channels.get(clip.channel) == clip) {
                    stop(clip.channel);
                }
            });
            player.setOnErrorListener((failed, what, extra) -> {
                if (channels.get(clip.channel) == clip) {
                    Log.w(TAG, "Playback error for " + clip.source + " (" + what + ", " + extra + ")");
                    stop(clip.channel);
                }
                return true;
            });
            player.setDataSource(new AudioData(data));
            player.prepareAsync();
        } catch (RuntimeException failure) {
            Log.w(TAG, "Unable to prepare " + clip.source, failure);
            stop(clip.channel);
        }
    }

    private void updatePlayback(Clip clip) {
        if (!clip.prepared) {
            return;
        }
        try {
            MediaPlayer player = clip.player;
            player.setLooping(clip.repeat);
            float effective = clip.volume * (clip.repeat ? bgmScale : seScale);
            player.setVolume(effective, effective);
            if (resumed && !clip.started) {
                player.start();
                clip.started = true;
                Log.d(TAG, "Playing " + clip.channel + " " + clip.source);
            } else if (!resumed && clip.started) {
                player.pause();
                clip.started = false;
            }
        } catch (RuntimeException failure) {
            Log.w(TAG, "Unable to play " + clip.source, failure);
            stop(clip.channel);
        }
    }

    private void fadeOrStop(String channel, long fadeMs) {
        Clip clip = channels.get(channel);
        if (clip == null) {
            return;
        }
        if (fadeMs > 0 && clip.started) {
            if (clip.finishFade != null) {
                return;
            }
            try {
                VolumeShaper.Configuration curve = new VolumeShaper.Configuration.Builder()
                        .setCurve(new float[]{0f, 1f}, new float[]{1f, 0f})
                        .setInterpolatorType(VolumeShaper.Configuration.INTERPOLATOR_TYPE_LINEAR)
                        .setDuration(fadeMs)
                        .build();
                clip.fade = clip.player.createVolumeShaper(curve);
                clip.fade.apply(VolumeShaper.Operation.PLAY);
                clip.finishFade = () -> stop(channel);
                playerThread.postDelayed(clip.finishFade, fadeMs);
                return;
            } catch (RuntimeException failure) {
                Log.w(TAG, "Unable to fade " + clip.source, failure);
            }
        }
        stop(channel);
    }

    private void checkWait() {
        if (afterPlayback == null) {
            return;
        }
        for (int i = 0; waitingFor != null && i < waitingFor.length(); i++) {
            long id = waitingFor.optLong(i, -1);
            for (Clip clip : channels.values()) {
                if (clip.id == id) {
                    return;
                }
            }
        }
        Runnable complete = afterPlayback;
        waitingFor = null;
        afterPlayback = null;
        complete.run();
    }

    private void clear() {
        for (Clip clip : channels.values()) {
            release(clip);
        }
        channels.clear();
        waitingFor = null;
        afterPlayback = null;
    }

    private void stop(String channel) {
        Clip clip = channels.remove(channel);
        if (clip != null) {
            release(clip);
            checkWait();
        }
    }

    private void release(Clip clip) {
        if (clip.read != null) {
            clip.read.cancel(true);
        }
        if (clip.finishFade != null) {
            playerThread.removeCallbacks(clip.finishFade);
        }
        if (clip.fade != null) {
            try {
                clip.fade.close();
            } catch (RuntimeException error) {
                Log.w(TAG, "Unable to close VolumeShaper for " + clip.source, error);
            }
        }
        if (clip.player != null) {
            try {
                clip.player.release();
            } catch (RuntimeException error) {
                Log.w(TAG, "Unable to release MediaPlayer for " + clip.source, error);
            }
        }
    }

    private static float volume(JSONObject event) {
        return Math.max(0, Math.min(100, event.optInt("volume", 100))) / 100f;
    }

    private static final class Clip {
        final String channel;
        final String source;
        final long id;
        boolean repeat;
        float volume;
        Future<?> read;
        MediaPlayer player;
        boolean prepared;
        boolean started;
        VolumeShaper fade;
        Runnable finishFade;

        Clip(String channel, String source, long id, boolean repeat, float volume) {
            this.channel = channel;
            this.source = source;
            this.id = id;
            this.repeat = repeat;
            this.volume = volume;
        }
    }

    private static final class AudioData extends MediaDataSource {
        private final byte[] data;

        AudioData(byte[] data) {
            this.data = data;
        }

        @Override
        public int readAt(long position, byte[] buffer, int offset, int size) {
            if (size == 0) {
                return 0;
            }
            if (position < 0 || position >= data.length) {
                return -1;
            }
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
