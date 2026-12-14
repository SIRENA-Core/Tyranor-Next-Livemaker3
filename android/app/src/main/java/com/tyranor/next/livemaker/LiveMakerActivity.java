package com.tyranor.next.livemaker;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.ColorStateList;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.media.AudioManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.text.TextUtils;
import android.text.InputFilter;
import android.text.InputType;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.PopupMenu;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Date;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Objects;
import java.text.DateFormat;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;

public final class LiveMakerActivity extends Activity {
    private static final String LEGACY_HISTORY = "history";
    private static final String HISTORY = "input_history";
    private static final String SESSION_ACTIVE = "session_active";
    private static final String STEP_COUNT = "step_count";
    private static final String DRAFT = "input_draft";
    private static final String TIMED_INDEX = "timed_index";
    private static final String TIMED_REMAINING = "timed_remaining";
    private static final String TAG = "TYN-LiveMaker";
    private static final int PANEL = Color.rgb(27, 36, 43);
    private static final int INK = Color.rgb(252, 243, 224);
    /** Preferred game font, matched case-insensitively; the game's CP932/PUA glyphs live here. */
    private static final String PREFERRED_FONT = "msgothicm_0.ttf";
    /** A game font is a few MB; anything far larger is unrelated data, not a text typeface. */
    private static final long FONT_SIZE_LIMIT = 64L * 1024 * 1024;
    /**
     * Process-wide single-entry cache so relaunching the same game does not re-parse its font.
     * Only touched from the UI thread (the scene content is decoded on the worker afterwards).
     */
    private static Typeface cachedFont;
    private static String cachedFontPath;

    private final ExecutorService worker = Executors.newSingleThreadExecutor();
    private final Handler main = new Handler(Looper.getMainLooper());
    private final SceneAudio audio = new SceneAudio();
    private final Runnable finishTimedFrame = this::nextTimedFrame;
    private Future<?> pending;
    private long generation;
    private Context hostUi;
    private LiveMakerSettings hostSettings = LiveMakerSettings.DEFAULTS;
    private File folder;
    private File archiveFile;
    private File saveDir;
    private CheckpointStore checkpoints;
    private NativeSaveStore nativeSaves;
    private String launchTitle;
    private boolean restoreActiveSession;
    private InputHistory legacyRestoreHistory;
    private int stepCount;
    /**
     * Snapshot of the last normal gameplay scene shown to the player. The
     * original save UI runs as its own scene, so a {@code GameSave} request
     * without an explicit {@code page}/{@code label} stores this earlier
     * position instead.
     */
    private byte[] baselineSnapshot;
    private String baselineSceneHash;
    private SceneAssets sceneAssets;
    private Scene playing;
    private int timedIndex;
    private long timedRemaining = -1;
    private long timedDeadline = -1;
    private boolean waitingForTimedAudio;
    private boolean resumed;

    private Scene currentScene;
    private EditText[] inputEditors;
    private Bundle restoredDraft;
    private ImageButton menuButton;
    private PopupMenu openMenu;
    private String missingArtwork;
    private boolean checkpointBusy;
    private StageView artwork;
    private SceneMovie movieOverlay;
    private ScrollView scroll;
    private LinearLayout panel;
    private boolean loading;

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        Intent launchIntent = getIntent();
        hostUi = LiveMakerHostUi.localized(this,
                launchIntent == null ? "" : launchIntent.getStringExtra("hostLocale"));
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        setVolumeControlStream(AudioManager.STREAM_MUSIC);
        createView();
        openLaunch(launchIntent, state);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        // LiveMakerLaunchActivity kills :game when gameDir or settings change; same-game resume
        // brings this task forward without discarding the active scene, while refreshing host locale.
        if (intent != null) {
            setIntent(intent);
            hostUi = LiveMakerHostUi.localized(this, intent.getStringExtra("hostLocale"));
            if (menuButton != null) {
                menuButton.setContentDescription(hostUi.getString(R.string.game_menu));
            }
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        state.putBoolean(SESSION_ACTIVE, currentScene != null || stepCount > 0);
        state.putInt(STEP_COUNT, stepCount);
        Bundle draft = inputEditors == null ? restoredDraft : saveTextDraft();
        if (draft != null) state.putBundle(DRAFT, draft);
        state.putInt(TIMED_INDEX, timedIndex);
        state.putLong(TIMED_REMAINING, timeLeft());
        super.onSaveInstanceState(state);
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        audio.setResumed(openMenu == null);
        if (movieOverlay != null) movieOverlay.setResumed(openMenu == null);
        hideSystemBars();
        scheduleTimedFrame();
    }

    @Override
    protected void onPause() {
        resumed = false;
        audio.setResumed(false);
        if (movieOverlay != null) movieOverlay.setResumed(false);
        timedRemaining = timeLeft();
        stopTimedClock();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        cancelPending();
        if (openMenu != null) openMenu.dismiss();
        audio.close();
        if (movieOverlay != null) movieOverlay.close();
        boolean changingConfigs = isChangingConfigurations();
        if (!changingConfigs) {
            worker.execute(() -> {
                try {
                    NativeScene.clearSession();
                } catch (Throwable error) {
                    Log.w(TAG, "Unable to release native runtime", error);
                }
            });
        }
        worker.shutdown();
        if (!changingConfigs) {
            try {
                // Allow any in-flight native save snapshot writes to flush cleanly before process exit.
                worker.awaitTermination(1500, TimeUnit.MILLISECONDS);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
        }
        super.onDestroy();
        if (!changingConfigs) {
            android.os.Process.killProcess(android.os.Process.myPid());
        }
    }

    private void openLaunch(Intent intent, Bundle state) {
        cancelPending();
        clearTextInput();
        resetSceneAudio(state != null);
        checkpointBusy = false;
        currentScene = null;
        missingArtwork = null;
        folder = null;
        archiveFile = null;
        saveDir = null;
        checkpoints = null;
        nativeSaves = null;
        clearBaseline();
        sceneAssets = new SceneAssets();
        restoreActiveSession = false;
        legacyRestoreHistory = null;
        stepCount = 0;
        if (state != null) {
            restoreActiveSession = state.getBoolean(SESSION_ACTIVE, false);
            stepCount = Math.max(0, state.getInt(STEP_COUNT, 0));
            try {
                byte[] restored = state.getByteArray(HISTORY);
                int[] legacy = state.getIntArray(LEGACY_HISTORY);
                if (restored != null) legacyRestoreHistory = InputHistory.restore(restored);
                else if (legacy != null) legacyRestoreHistory = InputHistory.fromLegacy(legacy);
                restoredDraft = state.getBundle(DRAFT);
            } catch (JSONException error) {
                Log.w(TAG, "Unable to restore previous activity state", error);
            }
        }
        timedIndex = state == null ? 0 : Math.max(0, state.getInt(TIMED_INDEX));
        timedRemaining = state == null ? -1 : state.getLong(TIMED_REMAINING, -1);
        hostUi = LiveMakerHostUi.localized(this, intent == null ? "" : intent.getStringExtra("hostLocale"));
        if (menuButton != null) {
            menuButton.setContentDescription(hostUi.getString(R.string.game_menu));
        }
        launchTitle = hostUi.getString(R.string.app_name);
        setHeader(launchTitle);
        if (intent == null) {
            showMessage(hostUi.getString(R.string.launch_from_tyn));
            return;
        }
        try {
            String path = intent.getStringExtra("gameDir");
            String archive = intent.getStringExtra("archivePath");
            String save = intent.getStringExtra("saveDir");
            if (TextUtils.isEmpty(path) || TextUtils.isEmpty(archive) || TextUtils.isEmpty(save)) {
                showMessage(hostUi.getString(R.string.launch_from_tyn));
                return;
            }
            folder = new File(path).getCanonicalFile();
            archiveFile = new File(archive).getCanonicalFile();
            saveDir = new File(save).getCanonicalFile();
            hostSettings = LiveMakerSettings.parse(
                    intent.getStringExtra("settingsJson"),
                    message -> Log.w(TAG, message));
            artwork.setHostSettings(hostSettings.effectiveTextSpeed(), hostSettings.effectiveScreenEffects());
            audio.setVolumeScales(hostSettings.bgmScale(), hostSettings.seScale());
            boolean showMenuButton = hostSettings.effectiveMenuButton();
            menuButton.setVisibility(showMenuButton ? View.VISIBLE : View.INVISIBLE);
            menuButton.setClickable(showMenuButton);
            menuButton.setImportantForAccessibility(showMenuButton
                    ? View.IMPORTANT_FOR_ACCESSIBILITY_YES
                    : View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            checkpoints = new CheckpointStore(archiveFile, saveDir);
            nativeSaves = new NativeSaveStore(saveDir, checkpoints);
            String title = intent.getStringExtra("gameName");
            if (!TextUtils.isEmpty(title)) {
                launchTitle = title;
                setHeader(title);
            }
        } catch (IOException | RuntimeException failure) {
            showMessage(hostUi.getString(R.string.launch_from_tyn));
            return;
        }
        openFolder();
    }

    private void openFolder() {
        if (!Environment.isExternalStorageManager() || !folder.isDirectory() || !folder.canRead()) {
            showMessage(hostUi.getString(R.string.unreadable_directory));
            return;
        }
        // Configure host-private save directory for Rust GetSaveCaption / ListSaveCaption.
        try {
            NativeScene.setSaveDir(saveDir.getPath().getBytes(StandardCharsets.UTF_8));
        } catch (Throwable error) {
            Log.w(TAG, "Unable to configure native save dir", error);
        }
        // Restore this game's persisted save screenshots from host-private storage.
        VirtualAssets.init(saveDir);
        // The game font must be in place before loadScene() decodes scene text.
        StageText.setCustomTypeface(externalTypeface(folder));
        showMessage(hostUi.getString(R.string.loading));
        if (restoreActiveSession) {
            restoreActiveSession = false;
            loadCurrentScene();
        } else if (legacyRestoreHistory != null) {
            InputHistory replay = legacyRestoreHistory;
            legacyRestoreHistory = null;
            loadHistory(replay);
        } else {
            loadFreshScene();
        }
    }

    /**
     * Loads a typeface shipped in the game folder, or null to keep the system font. The game
     * stores its text as CP932 with Private Use Area codepoints that only the bundled font maps
     * to Chinese glyphs, so this is required for readable dialogue. Missing or invalid fonts are
     * never fatal: callers fall back to the system font.
     */
    private static Typeface externalTypeface(File source) {
        File font = findFontFile(source);
        String path = font == null ? null : font.getAbsolutePath();
        if (path != null && path.equals(cachedFontPath)) return cachedFont;
        Typeface typeface = null;
        if (font != null) {
            try {
                typeface = Typeface.createFromFile(font);
            } catch (Throwable error) {
                Log.w(TAG, "Unable to load game font: " + path, error);
            }
        }
        cachedFontPath = path;
        cachedFont = typeface;
        return typeface;
    }

    /**
     * Picks the game font: the known CP932 font first (case-insensitive), otherwise the first
     * .ttf/.otf by name. Empty, oversized and non-file entries are ignored.
     */
    private static File findFontFile(File folder) {
        File[] entries = folder == null ? null : folder.listFiles();
        if (entries == null) return null;
        File preferred = null;
        List<File> fonts = new ArrayList<>();
        for (File entry : entries) {
            if (entry == null || !entry.isFile()) continue;
            String name = entry.getName().toLowerCase(Locale.ROOT);
            if (!name.endsWith(".ttf") && !name.endsWith(".otf")) continue;
            long size = entry.length();
            if (size <= 0 || size > FONT_SIZE_LIMIT) continue;
            if (name.equals(PREFERRED_FONT)) {
                if (preferred == null) preferred = entry;
            } else {
                fonts.add(entry);
            }
        }
        if (preferred != null) return preferred;
        if (fonts.isEmpty()) return null;
        Collections.sort(fonts, (first, second) ->
                first.getName().compareToIgnoreCase(second.getName()));
        return fonts.get(0);
    }

    private void cancelPending() {
        generation++;
        stopTimedClock();
        waitingForTimedAudio = false;
        playing = null;
        if (pending != null) {
            pending.cancel(true);
            pending = null;
        }
        loading = false;
        setControlsEnabled(true);
    }

    /** Applies a disabled state to every control that {@link #loadScene()} can start from. */
    private void setControlsEnabled(boolean enabled) {
        artwork.setEnabled(enabled);
        for (int i = 0; i < panel.getChildCount(); i++) {
            View child = panel.getChildAt(i);
            if (child instanceof Button || child instanceof EditText) {
                child.setEnabled(enabled);
            }
        }
    }

    private void loadFreshScene() {
        runSceneTask(() -> Scene.fromPayload(NativeScene.evaluate(scenePath(), InputHistory.EMPTY.bytes())));
    }

    private void loadCurrentScene() {
        runSceneTask(() -> Scene.fromPayload(NativeScene.currentScene(scenePath())));
    }

    private void loadHistory(InputHistory actions) {
        runSceneTask(() -> Scene.load(scenePath(), actions));
    }

    private void stepScene(String singleInputJson) {
        byte[] input = singleInputJson.getBytes(StandardCharsets.UTF_8);
        stepCount++;
        runSceneTask(() -> Scene.fromPayload(NativeScene.step(scenePath(), input)));
    }

    private void runSceneTask(Callable<Scene> producer) {
        long request = ++generation;
        byte[] path = folder.getPath().getBytes(StandardCharsets.UTF_8);
        // Resolve fallback text on the UI thread; a failure path may otherwise have to build
        // a message after the allocation that failed.
        String runtimeFailure = hostUi.getString(R.string.runtime_unavailable);
        String sceneFailure = hostUi.getString(R.string.scene_unavailable);
        loading = true;
        setControlsEnabled(false);
        pending = worker.submit(() -> {
            Scene scene = null;
            String failure = sceneFailure;
            try {
                scene = producer.call();
                if (scene != null && scene.error == null) {
                    captureSnapshotsOnWorker(scene);
                    renderBackCaptures(path, scene);
                }
            } catch (LinkageError error) {
                Log.w(TAG, "Unable to load native runtime", error);
                failure = runtimeFailure;
            } catch (Throwable error) {
                // OOM and other errors must not leave `loading` stuck forever.
                Log.w(TAG, "Unable to load scene", error);
            }
            Scene result = scene;
            String message = failure;
            try {
                runOnUiThread(() -> applyScene(request, path, result, message));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to deliver scene", error);
                main.post(() -> failLoad(request, message));
            }
        });
    }

    /**
     * Captures VM snapshots on the single worker thread immediately after a
     * scene is produced, before any later input can mutate the live VM.
     */
    private static void captureSnapshotsOnWorker(Scene scene) {
        if (scene == null || scene.error != null) return;
        try {
            if (gameplayScene(scene)) {
                scene.baselineSnapshot = validSnapshot(NativeScene.snapshot(-1));
            }
            for (SaveRequest request : scene.saveRequests) {
                if (request.hasResumeTarget) {
                    request.snapshot = validSnapshot(NativeScene.snapshot(request.slot));
                } else if (scene.currentSnapshot == null) {
                    scene.currentSnapshot = validSnapshot(NativeScene.snapshot(-1));
                }
            }
        } catch (Throwable error) {
            Log.w(TAG, "Unable to capture VM snapshot", error);
        }
    }

    /** Returns {@code raw} when it is a valid serialized VmSnapshot JSON object, else null. */
    private static byte[] validSnapshot(byte[] raw) {
        if (raw == null || raw.length < 2 || raw[0] != '{' || raw[raw.length - 1] != '}') {
            return null;
        }
        String head = new String(raw, 0, Math.min(raw.length, 32), StandardCharsets.UTF_8);
        if (head.startsWith("{\"error\":")) return null;
        return raw;
    }

    private void applyScene(long request, byte[] path, Scene result, String failure) {
        if (request != generation || isFinishing()) {
            return;
        }
        pending = null;
        try {
            if (result == null) {
                showScene(Scene.error(failure), null);
                return;
            }
            if (result.error != null) {
                showScene(result, null);
                return;
            }
            // Captures/copies belong to this scene even when it is an original
            // save/load menu whose request redirects the display below.
            applyVirtualRequests(result);
            applyNativeSaveRequests(result);
            if (result.loadRequests.length > 0) {
                startNativeLoad(result.loadRequests[0], request, path, result);
                return;
            }
            displayScene(request, path, result);
        } catch (Throwable error) {
            Log.w(TAG, "Unable to display scene", error);
            failLoad(request, failure);
        }
    }

    /** Starts the artwork load for an already validated scene payload. */
    private void displayScene(long request, byte[] path, Scene result) {
        orientForCanvas(result.width, result.height);
        playing = result;
        timedIndex = Math.min(timedIndex, result.timedFrames.length);
        setHeader(result.title.isEmpty() ? launchTitle : result.title);
        loadFrame(request, path);
    }

    /**
     * Last-resort recovery for a load failure: always releases the busy state and re-enables
     * the controls, even when building the error scene itself fails.
     */
    private void failLoad(long request, String message) {
        if (request != generation || isFinishing()) {
            return;
        }
        pending = null;
        loading = false;
        setControlsEnabled(true);
        try {
            showMessage(message);
        } catch (Throwable error) {
            Log.w(TAG, "Unable to display load failure", error);
        }
    }

    /**
     * Renders any back-buffer {@code SaveScreen(..., TRUE)} snapshots on the worker thread
     * before the UI thread switches stages.
     */
    private void renderBackCaptures(byte[] path, Scene scene) {
        SceneAssets assets = sceneAssets;
        for (ScreenCapture capture : scene.captures) {
            if (capture.backFrame == null) continue;
            try {
                String background = capture.backFrame.isNull("background")
                        ? null : capture.backFrame.optString("background", null);
                StageView.Content backStage = StageView.Content.load(path, capture.backFrame,
                        background, scene.width, scene.height, 0,
                        assets.forRevision(scene.archiveRevision));
                capture.renderedBack = StageView.renderStage(
                        backStage, capture.width, capture.height);
            } catch (Throwable error) {
                Log.w(TAG, "Unable to render back-buffer capture for " + capture.name, error);
            }
        }
    }

    /**
     * Handles the {@code SaveScreen}/{@code CopyFile} requests attached to a newly evaluated
     * scene. Captures happen before the stage switches, so the saved bitmap is the screen the
     * player was looking at; copies then move captures between {@code mem:} and {@code save:}.
     */
    private void applyVirtualRequests(Scene scene) {
        for (ScreenCapture capture : scene.captures) {
            try {
                Bitmap bitmap = capture.renderedBack != null
                        ? capture.renderedBack
                        : artwork.capture(capture.width, capture.height, capture.back);
                if (bitmap == null) {
                    Log.w(TAG, "Unable to capture the stage for " + capture.name);
                    continue;
                }
                VirtualAssets.store(capture.name, bitmap, capture.width, capture.height);
            } catch (Throwable error) {
                Log.w(TAG, "Unable to capture the stage for " + capture.name, error);
            }
        }
        for (FileCopy copy : scene.fileCopies) {
            if (!VirtualAssets.copy(copy.from, copy.to)) {
                Log.w(TAG, "Unable to copy virtual file " + copy.from + " -> " + copy.to);
            }
        }
    }

    /**
     * Writes the baseline position into the original save slot requested by the
     * game's save script. The write happens on the worker so the save menu scene
     * keeps rendering immediately; a failure only surfaces as a toast.
     */
    private void applyNativeSaveRequests(Scene scene) {
        for (SaveRequest request : scene.saveRequests) {
            // The game copies its in-memory capture to save:__savescr<N>.gal right
            // after GameSave; VirtualAssets persists that PNG. Re-create it only
            // when the copy is missing so stray warnings do not spam the log.
            String thumbnail = "save:__savescr" + request.slot + ".gal";
            if (VirtualAssets.get(thumbnail) == null) {
                VirtualAssets.copy("mem:__savescr.gal", thumbnail);
            }
            NativeSaveStore store = nativeSaveStore();
            final byte[] snapshot;
            final String identity;
            if (request.hasResumeTarget && request.snapshot != null) {
                snapshot = request.snapshot;
                identity = "";
            } else if (baselineSnapshot != null && baselineSceneHash != null) {
                snapshot = baselineSnapshot;
                identity = baselineSceneHash;
            } else if (scene.currentSnapshot != null) {
                snapshot = scene.currentSnapshot;
                identity = scene.checkpointIdentity(0);
            } else {
                snapshot = null;
                identity = null;
            }
            if (store == null || snapshot == null || identity == null) {
                Log.w(TAG, "Original save slot " + request.slot
                        + " has no gameplay position to store");
                Toast.makeText(hostUi, R.string.native_save_unavailable, Toast.LENGTH_SHORT).show();
                continue;
            }
            try {
                worker.execute(() -> {
                    try {
                        store.saveSnapshot(request.slot, request.caption, snapshot, identity, 0);
                        Log.i(TAG, "Original save slot " + request.slot + " written");
                    } catch (Throwable error) {
                        Log.w(TAG, "Unable to write original save slot " + request.slot, error);
                        main.post(() -> {
                            if (!isFinishing()) {
                                Toast.makeText(hostUi, R.string.native_save_failed,
                                        Toast.LENGTH_LONG).show();
                            }
                        });
                    }
                });
            } catch (RuntimeException rejected) {
                Log.w(TAG, "Unable to queue original save slot " + request.slot, rejected);
            }
        }
    }

    /**
     * Replaces the current position with an original save slot. The restore and
     * destination frame are decoded on the worker before the live scene changes; on
     * any failure the evaluated scene is shown normally plus a toast, so the game is
     * never left in a half-advanced state.
     */
    private void startNativeLoad(LoadRequest request, long token, byte[] path, Scene evaluated) {
        NativeSaveStore store = nativeSaveStore();
        if (store == null || checkpointBusy) {
            Log.w(TAG, "Original load slot " + request.slot + " cannot be started");
            Toast.makeText(hostUi, R.string.native_load_unavailable, Toast.LENGTH_LONG).show();
            displayScene(token, path, evaluated);
            return;
        }
        SceneAssets assets = sceneAssets;
        int slot = request.slot;
        loading = true;
        setControlsEnabled(false);
        pending = worker.submit(() -> {
            NativeLoad loaded = null;
            try {
                NativeSaveStore.Slot save = store.read(slot);
                Scene replay = save.isSnapshot()
                        ? Scene.fromPayload(NativeScene.restoreSnapshot(path, save.snapshot))
                        : Scene.load(path, save.inputs);
                if (replay.error != null) {
                    throw new IOException("Stored position could not be restored");
                }
                if (!save.sceneHash.isEmpty()
                        && !replay.checkpointIdentity(0).equals(save.sceneHash)) {
                    throw new IOException("Stored position could not be verified");
                }
                captureSnapshotsOnWorker(replay);
                renderBackCaptures(path, replay);
                StageView.Content stage = replay.timedFrames.length > 0 ? null
                        : StageView.Content.load(path, replay.finalFrame.properties,
                                replay.finalFrame.backgroundPath, replay.width, replay.height,
                                replay.stageOptions(),
                                assets.forRevision(replay.archiveRevision));
                loaded = new NativeLoad(replay, stage);
            } catch (Throwable error) {
                Log.w(TAG, "Unable to load original save slot " + slot, error);
            }
            NativeLoad result = loaded;
            try {
                runOnUiThread(() -> applyNativeLoad(token, slot, path, evaluated, result));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to deliver original load", error);
                main.post(() -> {
                    if (token == generation) displayScene(token, path, evaluated);
                });
            }
        });
    }

    private void applyNativeLoad(long token, int slot, byte[] path, Scene evaluated,
            NativeLoad loaded) {
        if (token != generation || isFinishing()) {
            return;
        }
        pending = null;
        if (loaded == null) {
            Toast.makeText(hostUi, R.string.native_load_unavailable, Toast.LENGTH_LONG).show();
            displayScene(token, path, evaluated);
            return;
        }
        cancelPending();
        clearTextInput();
        resetSceneAudio(true);
        clearBaseline();
        setHeader(loaded.scene.title.isEmpty() ? launchTitle : loaded.scene.title);
        if (loaded.scene.timedFrames.length > 0) {
            // Replay the destination scene's timed sequence instead of skipping it.
            beginTimedPlayback(loaded.scene, 0);
        } else {
            timedIndex = 0;
            timedRemaining = -1;
            showScene(loaded.scene, loaded.stage);
        }
    }

    /** Decoded original save position delivered from the worker. */
    private static final class NativeLoad {
        final Scene scene;
        final StageView.Content stage;

        NativeLoad(Scene scene, StageView.Content stage) {
            this.scene = scene;
            this.stage = stage;
        }
    }

    /**
     * Remembers the last normal gameplay scene so a later {@code GameSave} without
     * an explicit resume target can store the position the player was looking at,
     * not the save menu's scene.
     */
    private void recordBaseline(Scene scene) {
        if (scene.baselineSnapshot != null) {
            baselineSnapshot = scene.baselineSnapshot;
            baselineSceneHash = scene.checkpointIdentity(0);
        }
    }

    private void clearBaseline() {
        baselineSnapshot = null;
        baselineSceneHash = null;
    }

    private NativeSaveStore nativeSaveStore() {
        if (nativeSaves == null && saveDir != null) {
            nativeSaves = new NativeSaveStore(saveDir, checkpointStore());
        }
        return nativeSaves;
    }

    private void loadFrame(long request, byte[] path) {
        Scene scene = playing;
        int frameIndex = timedIndex;
        boolean timed = frameIndex < scene.timedFrames.length;
        Frame frame = timed ? scene.timedFrames[frameIndex] : scene.finalFrame;
        int options = timed ? 0 : scene.stageOptions();
        SceneAssets assets = sceneAssets;
        String sceneFailure = hostUi.getString(R.string.scene_unavailable);
        pending = worker.submit(() -> {
            StageView.Content stage = null;
            try {
                stage = StageView.Content.load(path, frame.properties, frame.backgroundPath,
                        scene.width, scene.height, options, assets.forRevision(scene.archiveRevision));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to load scene artwork", error);
            }
            StageView.Content result = stage;
            try {
                runOnUiThread(() -> applyFrame(request, scene, frame, frameIndex, timed, result,
                        sceneFailure));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to deliver scene artwork", error);
                main.post(() -> failLoad(request, sceneFailure));
            }
        });
    }

    private void applyFrame(long request, Scene scene, Frame frame, int frameIndex, boolean timed,
            StageView.Content stage, String failure) {
        if (request != generation || isFinishing()) {
            return;
        }
        pending = null;
        try {
            if (stage == null) {
                showScene(Scene.error(failure), null);
            } else if (timed) {
                // Timed frames inherit their scene's eligibility: a save-menu fade must not
                // replace the gameplay snapshot even though its frame JSON has no choices.
                showFrame(frame, stage, false, gameplayScene(scene));
                timedRemaining = timedRemaining < 0 ? frame.durationMs
                        : Math.min(timedRemaining, frame.durationMs);
                JSONArray waitAudio = frame.properties.optJSONArray("wait_audio");
                waitingForTimedAudio = waitAudio != null && waitAudio.length() > 0;
                audio.show(scenePath(), frame.properties, waitingForTimedAudio
                        ? () -> main.post(() -> completeTimedAudio(request, frameIndex)) : null);
                scheduleTimedFrame();
            } else {
                showScene(scene, stage);
            }
        } catch (Throwable error) {
            Log.w(TAG, "Unable to display scene artwork", error);
            failLoad(request, failure);
        }
    }

    private byte[] scenePath() {
        return folder.getPath().getBytes(StandardCharsets.UTF_8);
    }

    private long timeLeft() {
        return timedDeadline < 0 ? timedRemaining
                : Math.max(0, timedDeadline - SystemClock.uptimeMillis());
    }

    private void stopTimedClock() {
        main.removeCallbacks(finishTimedFrame);
        timedDeadline = -1;
    }

    private void scheduleTimedFrame() {
        if (resumed && openMenu == null && playing != null && pending == null && timedRemaining >= 0
                && (!waitingForTimedAudio || timedRemaining > 0)
                && timedDeadline < 0 && !isFinishing()) {
            timedDeadline = SystemClock.uptimeMillis() + timedRemaining;
            main.postAtTime(finishTimedFrame, timedDeadline);
        }
    }

    private void nextTimedFrame() {
        timedDeadline = -1;
        timedRemaining = 0;
        if (!resumed || openMenu != null || playing == null || isFinishing()) {
            return;
        }
        if (waitingForTimedAudio) {
            return;
        }
        timedIndex++;
        timedRemaining = -1;
        loadFrame(generation, scenePath());
    }

    private void completeTimedAudio(long request, int frameIndex) {
        if (request == generation && frameIndex == timedIndex) {
            waitingForTimedAudio = false;
            scheduleTimedFrame();
        }
    }

    private void resetSceneAudio(boolean restore) {
        audio.reset(restore);
        if (movieOverlay != null) movieOverlay.stop();
    }

    private void advance(int action) {
        if (loading || checkpointBusy || currentScene == null || currentScene.textInput != null) return;
        if (action < -1) return;
        acceptStep(Integer.toString(action));
    }

    private void slide(String name, int value) {
        if (loading || checkpointBusy || currentScene == null || currentScene.textInput != null) return;
        if (name == null || name.isEmpty() || !InputHistory.validField(name)) return;
        try {
            acceptStep(new JSONObject().put("slider", name).put("value", value).toString());
        } catch (JSONException invalid) {
            Log.w(TAG, "Unable to encode slider input", invalid);
        }
    }

    private void activateLink(int linkIndex) {
        if (loading || checkpointBusy || currentScene == null || currentScene.textInput != null) return;
        if (linkIndex < 0) return;
        try {
            acceptStep(new JSONObject().put("link", linkIndex).toString());
        } catch (JSONException invalid) {
            Log.w(TAG, "Unable to encode link input", invalid);
        }
    }

    private void acceptStep(String singleInputJson) {
        clearTextInput();
        timedIndex = 0;
        timedRemaining = -1;
        stepScene(singleInputJson);
    }

    private void restart() {
        if (loading || checkpointBusy) {
            return;
        }
        clearTextInput();
        resetSceneAudio(false);
        clearBaseline();
        stepCount = 0;
        timedIndex = 0;
        timedRemaining = -1;
        loadFreshScene();
    }

    private void showScene(Scene scene, StageView.Content stage) {
        loading = false;
        playing = null;
        timedRemaining = -1;
        waitingForTimedAudio = false;
        if (scene.error != null) {
            clearTextInput();
            resetSceneAudio(false);
            showMessage(scene.error);
            if (stepCount > 0) {
                addAction(hostUi.getString(R.string.restart), this::restart);
            }
            return;
        }
        currentScene = scene;
        boolean canAdvance = gameplayScene(scene);
        if (canAdvance) recordBaseline(scene);
        showFrame(scene.finalFrame, stage, canAdvance, canAdvance);
        audio.show(folder.getPath().getBytes(StandardCharsets.UTF_8), scene.finalFrame.properties, null);
        if (scene.textInput == null || scene.finished) clearTextInput();
        if (scene.finished) {
            scroll.setVisibility(View.VISIBLE);
            addAction(hostUi.getString(R.string.restart), this::restart);
        } else if (scene.textInput != null) {
            scroll.setVisibility(View.VISIBLE);
            showTextInput(scene);
        } else if (scene.backlogRequest != null) {
            showBacklog(scene, scene.backlogRequest);
        }
    }

    /**
     * True for a normal game scene. Choice menus, text input forms and the end screen are
     * overlays that must not become the base snapshot used by {@code SaveScreen}.
     */
    private static boolean gameplayScene(Scene scene) {
        return !scene.finished && scene.textInput == null && scene.choices.length == 0;
    }

    private void showFrame(Frame frame, StageView.Content stage, boolean canAdvance,
            boolean baseEligible) {
        panel.removeAllViews();
        scroll.setVisibility(View.GONE);
        artwork.show(stage, canAdvance, baseEligible);
        if (movieOverlay != null && folder != null) {
            movieOverlay.show(scenePath(), frame.properties);
        }
        if (stage.missingBackground && !Objects.equals(missingArtwork, frame.backgroundPath)) {
            missingArtwork = frame.backgroundPath;
            Toast.makeText(hostUi, hostUi.getString(R.string.background_unavailable, frame.backgroundPath),
                    Toast.LENGTH_SHORT).show();
        }
    }

    private void showMessage(String message) {
        clearTextInput();
        currentScene = null;
        artwork.show(null, false, false);
        if (movieOverlay != null) movieOverlay.stop();
        panel.removeAllViews();
        addText(message, 18, INK);
        scroll.setVisibility(View.VISIBLE);
        scroll.scrollTo(0, 0);
    }

    private void showTextInput(Scene scene) {
        TextInput form = scene.textInput;
        addText(form.prompt, 20, INK);
        Bundle draft = restoredDraft != null && scene.draftIdentity().equals(restoredDraft.getString("scene"))
                ? restoredDraft : null;
        restoredDraft = null;
        String[] values = draft == null ? null : draft.getStringArray("values");
        int[] selection = draft == null ? null : draft.getIntArray("selection");
        EditText[] editors = new EditText[form.fields.length];
        inputEditors = editors;
        for (int position = 0; position < editors.length; position++) {
            int index = position;
            boolean last = index == editors.length - 1;
            EditText editor = new EditText(this);
            editors[index] = editor;
            editor.setId(index == 0 ? R.id.input_field : View.generateViewId());
            editor.setSaveEnabled(false);
            editor.setSingleLine();
            editor.setTextColor(INK);
            editor.setContentDescription(editors.length == 1 && !form.prompt.isEmpty() ? form.prompt
                    : hostUi.getString(R.string.input_field_number, index + 1));
            boolean ascii = form.fields[index].imeMode == 3;
            editor.setRawInputType(InputType.TYPE_CLASS_TEXT | (ascii ? InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS : 0));
            editor.setImeOptions((last ? EditorInfo.IME_ACTION_DONE : EditorInfo.IME_ACTION_NEXT)
                    | (ascii ? EditorInfo.IME_FLAG_FORCE_ASCII : 0));
            editor.setFilters(new InputFilter[]{new InputFilter.LengthFilter(InputHistory.MAX_FIELD_BYTES)});
            editor.setText(values != null && values.length == editors.length ? values[index] : form.fields[index].text);
            editor.setOnEditorActionListener((view, action, event) -> {
                if (last && action == EditorInfo.IME_ACTION_DONE) {
                    submitTextInput(scene, editors, false);
                    return true;
                }
                if (!last && action == EditorInfo.IME_ACTION_NEXT) {
                    return editors[index + 1].requestFocus();
                }
                return false;
            });
            panel.addView(editor, new LinearLayout.LayoutParams(-1, -2));
        }
        int focused = draft == null ? -1 : draft.getInt("focus", -1);
        if (focused >= 0 && focused < editors.length) editors[focused].requestFocus();
        for (int index = 0; index < editors.length; index++) {
            EditText editor = editors[index];
            int end = editor.length();
            if (selection == null || selection.length != editors.length * 2) {
                editor.setSelection(end);
            } else {
                int start = Math.max(0, Math.min(end, selection[index * 2]));
                int finish = Math.max(0, Math.min(end, selection[index * 2 + 1]));
                editor.setSelection(start, finish);
            }
        }
        addAction(form.submitLabel.isEmpty() ? hostUi.getString(android.R.string.ok) : form.submitLabel,
                () -> submitTextInput(scene, editors, false)).setId(R.id.input_submit);
        if (form.cancelLabel != null) {
            addAction(form.cancelLabel.isEmpty() ? hostUi.getString(android.R.string.cancel) : form.cancelLabel,
                    () -> submitTextInput(scene, editors, true)).setId(R.id.input_cancel);
        }
    }

    private Bundle saveTextDraft() {
        if (currentScene == null || inputEditors == null) return null;
        Bundle draft = new Bundle();
        draft.putString("scene", currentScene.draftIdentity());
        draft.putStringArray("values", readInputFields(inputEditors));
        int[] selection = new int[inputEditors.length * 2];
        for (int i = 0; i < inputEditors.length; i++) {
            EditText editor = inputEditors[i];
            selection[i * 2] = editor.getSelectionStart();
            selection[i * 2 + 1] = editor.getSelectionEnd();
            if (editor.hasFocus()) draft.putInt("focus", i);
        }
        draft.putIntArray("selection", selection);
        return draft;
    }

    private static String[] readInputFields(EditText[] editors) {
        String[] fields = new String[editors.length];
        for (int i = 0; i < editors.length; i++) fields[i] = editors[i].getText().toString();
        return fields;
    }

    private void submitTextInput(Scene scene, EditText[] editors, boolean cancel) {
        if (loading || checkpointBusy || currentScene != scene || inputEditors != editors) return;
        String[] values = cancel ? null : readInputFields(editors);
        if (values != null) {
            for (int i = 0; i < values.length; i++) {
                if (!InputHistory.validField(values[i])) {
                    editors[i].setError(hostUi.getString(R.string.input_field_limit));
                    editors[i].requestFocus();
                    return;
                }
            }
        }
        try {
            if (cancel) {
                acceptStep("{\"cancel\":true}");
            } else {
                JSONArray fields = new JSONArray();
                for (String value : values) fields.put(value);
                acceptStep(new JSONObject().put("text", fields).toString());
            }
        } catch (JSONException invalid) {
            Log.w(TAG, "Unable to encode text input", invalid);
        }
    }

    private void clearTextInput() {
        if (inputEditors != null && getCurrentFocus() instanceof EditText) {
            View editor = getCurrentFocus();
            InputMethodManager keyboard = getSystemService(InputMethodManager.class);
            if (keyboard != null) keyboard.hideSoftInputFromWindow(editor.getWindowToken(), 0);
            editor.clearFocus();
        }
        inputEditors = null;
        restoredDraft = null;
    }

    private void createView() {
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        artwork = new StageView(this, this::advance, this::slide, this::activateLink);
        root.addView(artwork, new FrameLayout.LayoutParams(-1, -1));
        movieOverlay = new SceneMovie(this, () -> {
            if (currentScene != null && gameplayScene(currentScene)) {
                advance(-1);
            }
        });
        artwork.setTransformListener((ox, oy, sc) -> movieOverlay.updateStageTransform(ox, oy, sc));
        root.addView(movieOverlay.view(), new FrameLayout.LayoutParams(1, 1, Gravity.TOP | Gravity.START));

        // Permissions, errors and script input are transient overlays.
        scroll = new ScrollView(this);
        scroll.setVisibility(View.GONE);
        scroll.setFillViewport(false);
        GradientDrawable card = new GradientDrawable();
        card.setColor(PANEL);
        card.setCornerRadius(dp(12));
        scroll.setBackground(card);
        panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setPadding(dp(20), dp(16), dp(20), dp(12));
        scroll.addView(panel, new ScrollView.LayoutParams(-1, -2));
        root.addView(scroll, new FrameLayout.LayoutParams(-2, -2, Gravity.CENTER));
        root.addOnLayoutChangeListener((view, l, t, r, b, oldL, oldT, oldR, oldB) -> {
            int width = Math.max(dp(120), Math.min(dp(460), r - l - dp(32)));
            FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) scroll.getLayoutParams();
            if (lp.width != width) {
                lp.width = width;
                scroll.setLayoutParams(lp);
            }
        });

        menuButton = new ImageButton(this);
        menuButton.setId(R.id.game_menu);
        menuButton.setFocusable(false);
        menuButton.setContentDescription(hostUi.getString(R.string.game_menu));
        menuButton.setImageResource(R.drawable.game_menu);
        menuButton.setBackgroundResource(R.drawable.game_menu_background);
        menuButton.setPadding(dp(12), dp(12), dp(12), dp(12));
        menuButton.setOnClickListener(view -> showGameMenu());
        FrameLayout.LayoutParams corner = new FrameLayout.LayoutParams(dp(48), dp(48),
                Gravity.END | Gravity.TOP);
        corner.setMargins(dp(4), dp(4), dp(4), 0);
        root.addView(menuButton, corner);
        setContentView(root);
        root.post(this::hideSystemBars);
    }

    private void orientForCanvas(int width, int height) {
        if (width <= 0 || height <= 0) return;
        int orientation = width == height ? ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
                : width > height ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                : ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT;
        if (getRequestedOrientation() != orientation) setRequestedOrientation(orientation);
    }

    private void hideSystemBars() {
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsetsController controller = getWindow().getInsetsController();
            if (controller != null) {
                controller.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                controller.hide(WindowInsets.Type.systemBars());
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) hideSystemBars();
    }

    @Override
    public void onBackPressed() {
        showGameMenu();
    }

    private void showGameMenu() {
        if (openMenu != null || isFinishing()) return;
        PopupMenu popup = new PopupMenu(hostUi, menuButton, Gravity.END);
        boolean ready = folder != null && !loading && !checkpointBusy;
        popup.getMenu().add(0, R.string.backlog, 0, hostUi.getString(R.string.backlog))
                .setEnabled(ready && currentScene != null && currentScene.history.length > 0);
        popup.getMenu().add(0, R.string.save_progress, 1, hostUi.getString(R.string.save_progress))
                .setEnabled(ready && currentScene != null);
        popup.getMenu().add(0, R.string.load_progress, 2, hostUi.getString(R.string.load_progress))
                .setEnabled(ready);
        popup.getMenu().add(0, R.string.native_import, 3, hostUi.getString(R.string.native_import))
                .setEnabled(ready);
        popup.getMenu().add(0, R.string.close_game, 4, hostUi.getString(R.string.close_game));
        popup.setOnMenuItemClickListener(item -> {
            int id = item.getItemId();
            if (id == R.string.backlog) showBacklog(currentScene, null);
            else if (id == R.string.save_progress) chooseSlot(true);
            else if (id == R.string.load_progress) chooseSlot(false);
            else if (id == R.string.native_import) importNativeSave();
            else if (id == R.string.close_game) finish();
            return true;
        });
        timedRemaining = timeLeft();
        stopTimedClock();
        audio.setResumed(false);
        if (movieOverlay != null) movieOverlay.setResumed(false);
        openMenu = popup;
        popup.setOnDismissListener(closed -> {
            openMenu = null;
            if (resumed && !isFinishing() && !isDestroyed()) {
                audio.setResumed(true);
                if (movieOverlay != null) movieOverlay.setResumed(true);
                scheduleTimedFrame();
                hideSystemBars();
            }
        });
        popup.show();
    }

    private void showBacklog(Scene scene, BacklogRequest request) {
        if (scene == null || isFinishing()) return;
        HistoryEntry[] all = scene.history;
        if (all == null || all.length == 0) {
            Toast.makeText(hostUi, R.string.backlog_empty, Toast.LENGTH_SHORT).show();
            return;
        }
        int start = 0;
        int end = all.length;
        boolean cutBreak = false;
        if (request != null) {
            cutBreak = request.cutBreak;
            start = request.index < 0 ? Math.max(0, all.length + request.index)
                    : Math.min(all.length, request.index);
            if (request.count > 0) {
                end = Math.min(all.length, start + request.count);
            }
        }
        ScrollView container = new ScrollView(this);
        LinearLayout list = new LinearLayout(this);
        list.setOrientation(LinearLayout.VERTICAL);
        list.setPadding(dp(18), dp(14), dp(18), dp(14));
        for (int i = start; i < end; i++) {
            HistoryEntry entry = all[i];
            if (i > start && !cutBreak) {
                View divider = new View(this);
                divider.setBackgroundColor(0x33ffffff);
                LinearLayout.LayoutParams divLp = new LinearLayout.LayoutParams(-1, Math.max(1, dp(1)));
                divLp.topMargin = dp(8);
                divLp.bottomMargin = dp(8);
                list.addView(divider, divLp);
            }
            if (entry.speaker != null && !entry.speaker.isEmpty()) {
                TextView speakerView = new TextView(this);
                speakerView.setText(entry.speaker);
                speakerView.setTextColor(0xff9ad0ff);
                speakerView.setTextSize(15);
                speakerView.setTypeface(speakerView.getTypeface(), android.graphics.Typeface.BOLD);
                list.addView(speakerView, new LinearLayout.LayoutParams(-1, -2));
            }
            if (!entry.text.isEmpty()) {
                TextView bodyView = new TextView(this);
                bodyView.setText(entry.text);
                bodyView.setTextColor(INK);
                bodyView.setTextSize(15);
                bodyView.setLineSpacing(dp(3), 1f);
                LinearLayout.LayoutParams bodyLp = new LinearLayout.LayoutParams(-1, -2);
                if (cutBreak) bodyLp.bottomMargin = dp(4);
                list.addView(bodyView, bodyLp);
            }
        }
        container.addView(list, new ScrollView.LayoutParams(-1, -2));
        container.post(() -> container.fullScroll(View.FOCUS_DOWN));
        AlertDialog dialog = new AlertDialog.Builder(hostUi)
                .setTitle(R.string.backlog)
                .setView(container)
                .setPositiveButton(R.string.close, null)
                .create();
        dialog.setOnDismissListener(closed -> {
            if (resumed && !isFinishing() && !isDestroyed()) hideSystemBars();
        });
        dialog.show();
    }

    /**
     * Imports a native (original Windows engine) {@code save.dat} slot and
     * automatically resumes at its decoded chart/line. The imported state is
     * immediately snapshotted so the player can keep playing and save via either
     * the module save menu or the game's own save menu.
     */
    private void importNativeSave() {
        if (folder == null || loading || checkpointBusy) return;
        final List<File> saves = new ArrayList<>();
        File direct = findChildIgnoreCase(folder, "save.dat");
        File backupDir = findChildIgnoreCase(folder, "全CG存档");
        File backup = backupDir != null && backupDir.isDirectory()
                ? findChildIgnoreCase(backupDir, "save.dat") : null;
        if (direct != null && direct.isFile()) saves.add(direct);
        if (backup != null && backup.isFile() && !backup.equals(direct)) saves.add(backup);
        if (saves.isEmpty()) {
            Log.w(TAG, "No native save.dat in " + folder);
            Toast.makeText(hostUi, R.string.native_import_missing, Toast.LENGTH_LONG).show();
            return;
        }
        if (saves.size() == 1) {
            inspectNativeSave(saves.get(0));
            return;
        }
        String[] labels = new String[saves.size()];
        for (int index = 0; index < labels.length; index++) labels[index] = saves.get(index).getPath();
        new AlertDialog.Builder(hostUi).setTitle(R.string.native_import_choose)
                .setItems(labels, (dialog, index) -> inspectNativeSave(saves.get(index)))
                .setNegativeButton(android.R.string.cancel, null).show();
    }

    private static File findChildIgnoreCase(File directory, String target) {
        File[] children = directory == null ? null : directory.listFiles();
        if (children == null) return null;
        for (File child : children) {
            if (child != null && child.getName().equalsIgnoreCase(target)) {
                return child;
            }
        }
        return null;
    }

    /** Decodes the slot captions off the UI thread, then shows the slot list. */
    private void inspectNativeSave(File save) {
        byte[] folderPath = scenePath();
        byte[] savePath = save.getPath().getBytes(StandardCharsets.UTF_8);
        checkpointTask(() -> {
            JSONArray slots = null;
            try {
                slots = nativeSaveSlots(folderPath, savePath);
            } catch (Throwable error) {
                Log.w(TAG, "Unable to inspect native save " + save, error);
            }
            JSONArray result = slots;
            return () -> {
                if (result == null) {
                    Toast.makeText(hostUi, R.string.native_import_failed, Toast.LENGTH_LONG).show();
                } else if (result.length() == 0) {
                    Toast.makeText(hostUi, R.string.native_import_empty, Toast.LENGTH_LONG).show();
                } else {
                    try {
                        showNativeSlots(save, result);
                    } catch (Throwable error) {
                        Log.w(TAG, "Unable to list native save slots", error);
                        Toast.makeText(hostUi, R.string.native_import_failed,
                                Toast.LENGTH_LONG).show();
                    }
                }
            };
        });
    }

    /** Native slots with their original caption; newest (highest) slot first. */
    private static JSONArray nativeSaveSlots(byte[] folderPath, byte[] savePath)
            throws JSONException, IOException {
        byte[] payload = NativeScene.inspectSave(folderPath, savePath);
        if (payload == null) throw new IOException("Missing native save response");
        JSONObject json = new JSONObject(new String(payload, StandardCharsets.UTF_8));
        if (json.has("error")) throw new IOException(json.getString("error"));
        return json.getJSONArray("slots");
    }

    private void showNativeSlots(File save, JSONArray slots) throws JSONException {
        // The original menu numbers slots 0..49; the highest is the most recent.
        // Listing it first keeps the likely target visible without scrolling.
        Integer[] order = new Integer[slots.length()];
        final int[] numbers = new int[slots.length()];
        for (int index = 0; index < slots.length(); index++) {
            order[index] = index;
            numbers[index] = slots.getJSONObject(index).getInt("slot");
        }
        Arrays.sort(order, (first, second) -> Integer.compare(numbers[second], numbers[first]));
        String[] labels = new String[slots.length()];
        for (int position = 0; position < labels.length; position++) {
            JSONObject item = slots.getJSONObject(order[position]);
            String caption = item.optString("caption", "");
            labels[position] = hostUi.getString(R.string.native_import_slot, numbers[order[position]],
                    caption.isEmpty() ? hostUi.getString(R.string.empty_slot) : caption);
        }
        new AlertDialog.Builder(hostUi)
                .setTitle(hostUi.getString(R.string.native_import) + " · " + save.getName())
                .setItems(labels,
                        (dialog, position) -> startNativeImport(save, numbers[order[position]], ""))
                .setNegativeButton(android.R.string.cancel, null).show();
    }

    /**
     * Runs the native import on the worker, captures its VM snapshot so later
     * saves persist the imported state, and displays the returned scene.
     */
    private void startNativeImport(File save, int slot, String script) {
        if (folder == null || isFinishing()) return;
        cancelPending();
        long token = generation;
        byte[] folderPath = scenePath();
        byte[] savePath = save.getPath().getBytes(StandardCharsets.UTF_8);
        byte[] target = script.getBytes(StandardCharsets.UTF_8);
        loading = true;
        setControlsEnabled(false);
        showMessage(hostUi.getString(R.string.native_import_loading, slot));
        pending = worker.submit(() -> {
            Scene imported = null;
            try {
                imported = Scene.fromPayload(NativeScene.jumpSave(folderPath, savePath, slot, target));
                if (imported != null && imported.error == null) {
                    captureSnapshotsOnWorker(imported);
                    renderBackCaptures(folderPath, imported);
                }
            } catch (Throwable error) {
                Log.w(TAG, "Unable to import native save slot " + slot, error);
            }
            Scene result = imported;
            try {
                runOnUiThread(() -> applyNativeImport(token, slot, result));
            } catch (Throwable error) {
                Log.w(TAG, "Unable to deliver native save import", error);
                main.post(() -> failLoad(token, hostUi.getString(R.string.native_import_failed)));
            }
        });
    }

    private void applyNativeImport(long token, int slot, Scene scene) {
        if (token != generation || isFinishing()) return;
        pending = null;
        if (scene == null || scene.error != null) {
            loading = false;
            setControlsEnabled(true);
            resetSceneAudio(false);
            showScene(scene != null ? scene : Scene.error(hostUi.getString(R.string.native_import_failed)), null);
            return;
        }
        try {
            clearTextInput();
            resetSceneAudio(true);
            clearBaseline();
            stepCount = 1;
            timedIndex = 0;
            timedRemaining = -1;
            Toast.makeText(hostUi, hostUi.getString(R.string.native_import_loaded, slot), Toast.LENGTH_SHORT).show();
            if (scene.timedFrames.length > 0) {
                beginTimedPlayback(scene, 0);
            } else {
                displayScene(token, scenePath(), scene);
            }
        } catch (Throwable error) {
            Log.w(TAG, "Unable to display native save slot " + slot, error);
            loading = false;
            setControlsEnabled(true);
            showScene(Scene.error(hostUi.getString(R.string.native_import_failed)), null);
        }
    }

    private void chooseSlot(boolean writing) {
        if (folder == null || loading || checkpointBusy || (writing && currentScene == null)) return;
        CheckpointStore store = checkpointStore();
        if (store == null) return;
        checkpointTask(() -> {
            long[] dates = store.slots();
            return () -> showSlots(store, dates, writing);
        });
    }

    /** Every checkpoint operation reuses one store so its archive digest cache survives. */
    private CheckpointStore checkpointStore() {
        if (checkpoints == null && archiveFile != null && saveDir != null) {
            checkpoints = new CheckpointStore(archiveFile, saveDir);
        }
        return checkpoints;
    }

    private void showSlots(CheckpointStore store, long[] dates, boolean writing) {
        long session = generation;
        String[] labels = new String[dates.length];
        Locale uiLocale = hostUi.getResources().getConfiguration().getLocales().get(0);
        DateFormat dateFormat = DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT,
                uiLocale != null ? uiLocale : Locale.getDefault());
        for (int i = 0; i < dates.length; i++) {
            String info = dates[i] == 0 ? hostUi.getString(R.string.empty_slot)
                    : dateFormat.format(new Date(dates[i]));
            labels[i] = hostUi.getString(R.string.slot_label, i + 1, info);
        }
        new AlertDialog.Builder(hostUi).setTitle(writing ? R.string.save_progress : R.string.load_progress)
                .setItems(labels, (dialog, index) -> {
                    if (session != generation) return;
                    int slot = index + 1;
                    if (!writing) {
                        if (dates[index] != 0) loadSlot(store, slot);
                        else Toast.makeText(hostUi, R.string.empty_slot, Toast.LENGTH_SHORT).show();
                    } else if (dates[index] == 0) {
                        saveSlot(store, slot);
                    } else {
                        new AlertDialog.Builder(hostUi).setMessage(hostUi.getString(R.string.replace_slot, slot))
                                .setPositiveButton(R.string.save_progress, (d, w) -> {
                                    if (session == generation) saveSlot(store, slot);
                                })
                                .setNegativeButton(android.R.string.cancel, null).show();
                    }
                }).setNegativeButton(android.R.string.cancel, null).show();
    }

    /**
     * The frame the scene should resume from. A checkpoint is only reachable once the current
     * scene's timed sequence has finished, so recording its start index replays the sequence
     * instead of skipping it on load; a partial index is still preserved if one ever occurs.
     */
    private int resumeTimedIndex(Scene scene) {
        return timedIndex >= 0 && timedIndex < scene.timedFrames.length ? timedIndex : 0;
    }

    private void saveSlot(CheckpointStore store, int slot) {
        if (currentScene == null) return;
        Scene scene = currentScene;
        int resume = resumeTimedIndex(scene);
        String identity = scene.checkpointIdentity(resume);
        checkpointTask(() -> {
            byte[] snapshot = validSnapshot(NativeScene.snapshot(-1));
            if (snapshot == null) throw new IOException("Unable to snapshot active session");
            store.saveSnapshot(slot, snapshot, identity, resume);
            return () -> Toast.makeText(hostUi, hostUi.getString(R.string.slot_saved, slot), Toast.LENGTH_SHORT).show();
        });
    }

    private void loadSlot(CheckpointStore store, int slot) {
        byte[] path = scenePath();
        SceneAssets assets = sceneAssets;
        checkpointTask(() -> {
            CheckpointStore.Checkpoint cp = store.read(slot);
            Scene result = cp.isSnapshot()
                    ? Scene.fromPayload(NativeScene.restoreSnapshot(path, cp.snapshot))
                    : Scene.load(path, cp.inputs);
            if (result.error != null) throw new IOException("Stored position could not be restored");
            // Formats 3 and 4 hash the timed index and complete rendered frame; older formats
            // are verified with the weaker identity they were written with.
            String identity = cp.version >= 3
                    ? result.checkpointIdentity(cp.timedIndex)
                    : result.checkpointIdentity(cp.legacy());
            if (!identity.equals(cp.sceneHash)) {
                throw new IOException("Stored position could not be verified");
            }
            captureSnapshotsOnWorker(result);
            renderBackCaptures(path, result);
            int resume = Math.min(cp.timedIndex, result.timedFrames.length);
            // Decode the destination before changing the live scene.
            StageView.Content stage = resume < result.timedFrames.length ? null
                    : StageView.Content.load(path, result.finalFrame.properties,
                            result.finalFrame.backgroundPath, result.width, result.height,
                            result.stageOptions(), assets.forRevision(result.archiveRevision));
            return () -> {
                cancelPending();
                clearTextInput();
                resetSceneAudio(true);
                clearBaseline();
                stepCount = 1;
                setHeader(result.title.isEmpty() ? launchTitle : result.title);
                if (resume < result.timedFrames.length) {
                    beginTimedPlayback(result, resume);
                } else {
                    timedIndex = resume;
                    timedRemaining = -1;
                    showScene(result, stage);
                }
            };
        });
    }

    /** Starts timed playback for a restored scene, reusing the normal frame pipeline. */
    private void beginTimedPlayback(Scene scene, int index) {
        playing = scene;
        timedIndex = index;
        timedRemaining = -1;
        waitingForTimedAudio = false;
        loading = true;
        setControlsEnabled(false);
        loadFrame(generation, scenePath());
    }

    private void checkpointTask(Callable<Runnable> work) {
        if (checkpointBusy || loading || isFinishing()) return;
        checkpointBusy = true;
        long session = generation;
        worker.execute(() -> {
            Runnable deliver = null;
            try {
                deliver = work.call();
            } catch (Throwable problem) {
                // Errors (including OOM) must still release the busy state below.
                Log.w(TAG, "Checkpoint operation failed", problem);
            }
            Runnable result = deliver;
            try {
                runOnUiThread(() -> {
                    if (session != generation || isFinishing() || isDestroyed()) return;
                    checkpointBusy = false;
                    try {
                        if (result == null) {
                            Toast.makeText(hostUi, R.string.checkpoint_failed, Toast.LENGTH_LONG).show();
                        } else {
                            result.run();
                        }
                    } catch (Throwable failure) {
                        Log.w(TAG, "Checkpoint result failed", failure);
                    }
                });
            } catch (Throwable error) {
                Log.w(TAG, "Unable to deliver checkpoint", error);
                main.post(() -> {
                    if (session == generation) checkpointBusy = false;
                });
            }
        });
    }

    private void setHeader(String title) {
        setTitle(title);
    }

    private void addText(String text, int size, int color) {
        if (text.isEmpty()) {
            return;
        }
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextColor(color);
        view.setTextSize(size);
        view.setLineSpacing(dp(4), 1);
        LinearLayout.LayoutParams layout = new LinearLayout.LayoutParams(-1, -2);
        layout.bottomMargin = dp(10);
        panel.addView(view, layout);
    }

    private Button addAction(String text, Runnable action) {
        Button button = new Button(this);
        button.setText(text);
        button.setAllCaps(false);
        button.setTextColor(INK);
        button.setBackgroundTintList(ColorStateList.valueOf(Color.rgb(55, 69, 77)));
        button.setOnClickListener(view -> action.run());
        panel.addView(button, new LinearLayout.LayoutParams(-1, -2));
        return button;
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private static final class SceneAssets {
        private String revision;
        private final StageView.AssetCache cache = new StageView.AssetCache();

        StageView.AssetCache forRevision(String revision) {
            if (!Objects.equals(this.revision, revision)) {
                cache.evictAll();
                this.revision = revision;
            }
            return cache;
        }
    }

    /** Deterministic JSON text (object keys sorted) so identity hashes are stable. */
    private static String canonical(Object value) {
        if (value == null || value == JSONObject.NULL) return "null";
        if (value instanceof JSONObject) {
            JSONObject object = (JSONObject) value;
            ArrayList<String> keys = new ArrayList<String>();
            for (Iterator<String> keysIterator = object.keys(); keysIterator.hasNext();) {
                keys.add(keysIterator.next());
            }
            Collections.sort(keys);
            StringBuilder out = new StringBuilder("{");
            for (int i = 0; i < keys.size(); i++) {
                if (i > 0) out.append(',');
                out.append(JSONObject.quote(keys.get(i))).append(':')
                        .append(canonical(object.opt(keys.get(i))));
            }
            return out.append('}').toString();
        }
        if (value instanceof JSONArray) {
            JSONArray array = (JSONArray) value;
            StringBuilder out = new StringBuilder("[");
            for (int i = 0; i < array.length(); i++) {
                if (i > 0) out.append(',');
                out.append(canonical(array.opt(i)));
            }
            return out.append(']').toString();
        }
        if (value instanceof String) return JSONObject.quote((String) value);
        if (value instanceof Boolean || value instanceof Number) return String.valueOf(value);
        return JSONObject.quote(String.valueOf(value));
    }

    private static final class Scene {
        final String title;
        final String[] choices;
        final boolean finished;
        final int width;
        final int height;
        final Frame finalFrame;
        final Frame[] timedFrames;
        final TextInput textInput;
        final String archiveRevision;
        final String error;
        /** Screenshot requests recorded while producing this scene. */
        final ScreenCapture[] captures;
        /** Virtual file copies recorded while producing this scene. */
        final FileCopy[] fileCopies;
        /** Original save-slot write requests recorded while producing this scene. */
        final SaveRequest[] saveRequests;
        /** Original save-slot load requests recorded while producing this scene. */
        final LoadRequest[] loadRequests;
        /** Dialogue backlog entries committed so far. */
        final HistoryEntry[] history;
        /** One-shot backlog modal request triggered by CallHist (0x1D). */
        final BacklogRequest backlogRequest;
        /** Parsed scene payload without host-only fields, used for identity hashing. */
        final JSONObject source;
        /** VM snapshot captured on the worker when this scene is a gameplay baseline. */
        byte[] baselineSnapshot;
        /** Fallback VM snapshot captured on the worker when GameSave needs one. */
        byte[] currentSnapshot;

        Scene(String title, String[] choices, boolean finished, int width, int height,
                Frame finalFrame, Frame[] timedFrames, TextInput textInput, String archiveRevision,
                String error, JSONObject source, ScreenCapture[] captures, FileCopy[] fileCopies,
                SaveRequest[] saveRequests, LoadRequest[] loadRequests, HistoryEntry[] history,
                BacklogRequest backlogRequest) {
            this.title = title;
            this.choices = choices;
            this.finished = finished;
            this.width = width;
            this.height = height;
            this.finalFrame = finalFrame;
            this.timedFrames = timedFrames;
            this.textInput = textInput;
            this.archiveRevision = archiveRevision;
            this.error = error;
            this.source = source;
            this.captures = captures;
            this.fileCopies = fileCopies;
            this.saveRequests = saveRequests;
            this.loadRequests = loadRequests;
            this.history = history;
            this.backlogRequest = backlogRequest;
        }

        int stageOptions() {
            return finished || textInput != null ? 0 : choices.length;
        }

        /** Checkpoint format 1 and 2 identity; unchanged so existing saves still verify. */
        String checkpointIdentity(boolean legacy) {
            JSONArray labels = new JSONArray();
            for (String choice : choices) labels.put(choice);
            JSONArray signature = new JSONArray().put(title).put(finished).put(finalFrame.text)
                    .put(finalFrame.backgroundPath == null ? "" : finalFrame.backgroundPath).put(labels);
            if (!legacy && textInput != null) signature.put(textInput.properties);
            return CheckpointStore.hash(signature.toString());
        }

        /**
         * Checkpoint format 3 identity: the resume index plus the full rendered frame and the
         * whole scene payload (timed frames, image/message layers, audio, VM-visible state).
         * Compared with the format 1/2 identity this also covers arbitrary background layers,
         * fill layers and timed-frame contents, so two different replay positions cannot
         * collide on title/text/background/choices alone.
         */
        String checkpointIdentity(int timedIndex) {
            Frame frame = timedIndex >= 0 && timedIndex < timedFrames.length
                    ? timedFrames[timedIndex] : finalFrame;
            StringBuilder signature = new StringBuilder("checkpoint-3\n");
            signature.append(timedIndex).append('\n');
            signature.append(canonical(source)).append('\n');
            signature.append(canonical(frame.properties));
            return CheckpointStore.hash(signature.toString());
        }

        String draftIdentity() {
            return archiveRevision + ":" + checkpointIdentity(false);
        }

        static Scene error(String message) {
            return new Scene("", new String[0], true, 0, 0, null, new Frame[0], null, "", message,
                    null, new ScreenCapture[0], new FileCopy[0], new SaveRequest[0], new LoadRequest[0],
                    new HistoryEntry[0], null);
        }

        static Scene load(byte[] folder, InputHistory history) throws JSONException {
            return fromPayload(NativeScene.evaluate(folder, history.bytes()));
        }

        /** Decodes the JSON produced by evaluate or jumpSave (null = failure). */
        static Scene fromPayload(byte[] payload) throws JSONException {
            if (payload == null) {
                throw new JSONException("Missing native scene response");
            }
            JSONObject json = new JSONObject(new String(payload, StandardCharsets.UTF_8));
            if (json.has("error")) {
                return error(json.getString("error"));
            }
            JSONArray warnings = json.optJSONArray("warnings");
            if (warnings != null) {
                for (int index = 0; index < warnings.length(); index++) {
                    Log.w(TAG, "Runtime warning: " + warnings.optString(index));
                }
            }
            String title = json.isNull("title") ? "" : json.getString("title");
            JSONArray options = json.getJSONArray("choices");
            String[] choices = new String[options.length()];
            for (int index = 0; index < choices.length; index++) {
                choices[index] = options.getString(index);
            }
            boolean finished = json.getBoolean("finished");
            JSONArray sequence = json.optJSONArray("timed_frames");
            Frame[] timedFrames = new Frame[sequence == null ? 0 : sequence.length()];
            for (int i = 0; i < timedFrames.length; i++) {
                JSONObject properties = sequence.getJSONObject(i);
                timedFrames[i] = new Frame(properties, properties.getLong("duration_ms"));
            }
            TextInput form = json.isNull("text_input") ? null : new TextInput(json.getJSONObject("text_input"));
            int width = json.optInt("canvas_width");
            int height = json.optInt("canvas_height");
            JSONArray captureItems = json.optJSONArray("captures");
            ScreenCapture[] captures = new ScreenCapture[captureItems == null ? 0 : captureItems.length()];
            for (int index = 0; index < captures.length; index++) {
                captures[index] = new ScreenCapture(captureItems.getJSONObject(index));
            }
            JSONArray copyItems = json.optJSONArray("file_copies");
            FileCopy[] copies = new FileCopy[copyItems == null ? 0 : copyItems.length()];
            for (int index = 0; index < copies.length; index++) {
                copies[index] = new FileCopy(copyItems.getJSONObject(index));
            }
            JSONArray saveItems = json.optJSONArray("save_requests");
            SaveRequest[] saves = new SaveRequest[saveItems == null ? 0 : saveItems.length()];
            for (int index = 0; index < saves.length; index++) {
                saves[index] = new SaveRequest(saveItems.getJSONObject(index));
            }
            JSONArray loadItems = json.optJSONArray("load_requests");
            LoadRequest[] loads = new LoadRequest[loadItems == null ? 0 : loadItems.length()];
            for (int index = 0; index < loads.length; index++) {
                loads[index] = new LoadRequest(loadItems.getJSONObject(index));
            }
            JSONArray historyItems = json.optJSONArray("history");
            HistoryEntry[] history = new HistoryEntry[historyItems == null ? 0 : historyItems.length()];
            for (int index = 0; index < history.length; index++) {
                history[index] = new HistoryEntry(historyItems.getJSONObject(index));
            }
            JSONObject backlogObj = json.optJSONObject("backlog_request");
            BacklogRequest backlogRequest = backlogObj == null ? null : new BacklogRequest(backlogObj);
            // Keep the revision for asset-cache invalidation but out of the identity: it is
            // process-local and would change after a restart even for identical game files.
            // Host-only requests are consumed once, so they stay out of the identity too.
            String revision = json.optString("archive_revision", "");
            json.remove("archive_revision");
            json.remove("captures");
            json.remove("file_copies");
            json.remove("save_requests");
            json.remove("load_requests");
            json.remove("backlog_request");
            return new Scene(title, choices, finished, width, height, new Frame(json, 0),
                    timedFrames, form, revision, null, json, captures, copies, saves, loads,
                    history, backlogRequest);
        }
    }

    private static final class ScreenCapture {
        final String name;
        final int width;
        final int height;
        final boolean back;
        final JSONObject backFrame;
        Bitmap renderedBack;

        ScreenCapture(JSONObject properties) throws JSONException {
            name = properties.getString("name");
            width = properties.optInt("width", 0);
            height = properties.optInt("height", 0);
            back = properties.optBoolean("back", false);
            backFrame = properties.optJSONObject("back_frame");
        }
    }

    private static final class FileCopy {
        final String from;
        final String to;

        FileCopy(JSONObject properties) throws JSONException {
            from = properties.getString("from");
            to = properties.getString("to");
        }
    }

    /** Original `GameSave` request: slot number, caption and optional resume page/label. */
    private static final class SaveRequest {
        final int slot;
        final String caption;
        final String page;
        final int label;
        final boolean hasResumeTarget;
        byte[] snapshot;

        SaveRequest(JSONObject properties) throws JSONException {
            slot = properties.getInt("slot");
            caption = properties.optString("caption", "");
            page = properties.optString("page", "");
            label = properties.optInt("label", 0);
            hasResumeTarget = !page.isEmpty() || properties.has("label");
        }
    }

    /** Original `GameLoad` request: slot number selected in the game's load menu. */
    private static final class LoadRequest {
        final int slot;

        LoadRequest(JSONObject properties) throws JSONException {
            slot = properties.getInt("slot");
        }
    }

    private static final class HistoryEntry {
        final String speaker;
        final String text;

        HistoryEntry(JSONObject properties) {
            speaker = properties.isNull("speaker") ? null : properties.optString("speaker", null);
            text = properties.optString("text", "");
        }
    }

    private static final class BacklogRequest {
        final int index;
        final int count;
        final boolean cutBreak;

        BacklogRequest(JSONObject properties) {
            index = properties.optInt("index", 0);
            count = properties.optInt("count", 0);
            cutBreak = properties.optBoolean("cut_break", false);
        }
    }

    private static final class TextInput {
        final JSONObject properties;
        final String prompt;
        final TextField[] fields;
        final String submitLabel;
        final String cancelLabel;

        TextInput(JSONObject properties) throws JSONException {
            this.properties = properties;
            prompt = properties.getString("prompt");
            submitLabel = properties.getString("submit_label");
            cancelLabel = properties.isNull("cancel_label") ? null : properties.getString("cancel_label");
            JSONArray definitions = properties.getJSONArray("fields");
            // A zero-field form is a button-only dialog (OK / Cancel).
            if (definitions.length() > InputHistory.MAX_FIELDS) {
                throw new JSONException("Invalid text input form");
            }
            fields = new TextField[definitions.length()];
            for (int i = 0; i < fields.length; i++) fields[i] = new TextField(definitions.getJSONObject(i));
        }
    }

    private static final class TextField {
        final String text;
        final int imeMode;

        TextField(JSONObject properties) throws JSONException {
            text = properties.getString("text");
            imeMode = properties.getInt("ime_mode");
        }
    }

    private static final class Frame {
        final JSONObject properties;
        final String text;
        final String backgroundPath;
        final long durationMs;

        Frame(JSONObject properties, long durationMs) throws JSONException {
            this.properties = properties;
            this.text = properties.getString("text");
            this.backgroundPath = properties.isNull("background")
                    ? null : properties.getString("background");
            this.durationMs = durationMs;
        }
    }
}
