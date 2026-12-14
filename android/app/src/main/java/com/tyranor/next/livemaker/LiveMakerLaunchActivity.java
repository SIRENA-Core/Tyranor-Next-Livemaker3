package com.tyranor.next.livemaker;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.util.Log;

import org.json.JSONObject;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.List;
import java.util.Locale;

/**
 * The only public entry point. Game archives stay strictly read-only in the directory provided by TYN;
 * saves and runtime assets are isolated under {@code filesDir/games/<GAME_KEY>/userdata}.
 */
public final class LiveMakerLaunchActivity extends Activity {
    private static final String TAG = "TYN-LiveMaker";
    private boolean requestedPermission;

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        launch();
    }

    @Override
    public void onResume() {
        super.onResume();
        if (requestedPermission) {
            requestedPermission = false;
            launch();
        }
    }

    private void launch() {
        Context ui = this;
        String gameName = "";
        try {
            Bundle extras = getIntent().getExtras();
            if (extras == null) extras = new Bundle();
            Object locale = extras.get(LiveMakerLaunchRequest.PREFIX + "LOCALE");
            ui = LiveMakerHostUi.localized(this, locale instanceof String ? (String) locale : "");
            if (!LiveMakerLaunchRequest.ACTION_RUN.equals(getIntent().getAction())) {
                throw new IllegalArgumentException(ui.getString(R.string.launch_from_tyn));
            }
            LiveMakerLaunchRequest request = LiveMakerLaunchRequest.parse(
                    extras::get,
                    message -> Log.w(TAG, message));
            gameName = request.gameName;
            if (!request.gameId.isEmpty()) {
                Log.d(TAG, "TYN game ID hash=" + Integer.toHexString(request.gameId.hashCode()));
            }
            File root = new File(request.gameDir).getCanonicalFile();
            String path = root.getPath();
            String lowerSlash = (path + "/").toLowerCase(Locale.ROOT);
            if (!path.startsWith("/storage/")
                    || lowerSlash.contains("/android/data/")
                    || lowerSlash.contains("/android/obb/")) {
                throw new IllegalArgumentException(ui.getString(R.string.shared_storage_required));
            }
            if (!Environment.isExternalStorageManager()) {
                final Context dialogUi = ui;
                AlertDialog.Builder dialog = new AlertDialog.Builder(dialogUi)
                        .setMessage(R.string.storage_permission)
                        .setPositiveButton(R.string.open_settings, (d, w) -> {
                            requestedPermission = true;
                            try {
                                startActivity(new Intent(
                                        Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                                        Uri.parse("package:" + getPackageName())));
                            } catch (RuntimeException primaryFailed) {
                                try {
                                    startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
                                } catch (RuntimeException fallbackFailed) {
                                    requestedPermission = false;
                                    Log.e(TAG, "无法打开所有文件访问权限设置页", fallbackFailed);
                                    finish();
                                }
                            }
                        })
                        .setNegativeButton(android.R.string.cancel, (d, w) -> finish())
                        .setOnCancelListener(d -> finish());
                if (!gameName.isEmpty()) dialog.setTitle(gameName);
                dialog.show();
                return;
            }
            if (!root.isDirectory() || !root.canRead()) {
                throw new IllegalArgumentException(ui.getString(R.string.unreadable_directory));
            }

            // Fail in the launcher's normal error UI rather than crashing inside the :game process.
            System.loadLibrary("livemaker_android");
            String archivePath = resolveGameArchive(path, ui);

            String key = LiveMakerRunningGame.gameKey(path);
            File saveDir = new File(getFilesDir(), "games/" + key + "/userdata");
            if (!saveDir.isDirectory() && !saveDir.mkdirs()) {
                throw new IllegalStateException(ui.getString(R.string.save_dir_failed));
            }

            Intent game = new Intent(this, LiveMakerActivity.class);
            game.putExtra("gameDir", path);
            game.putExtra("archivePath", archivePath);
            game.putExtra("saveDir", saveDir.getPath());
            game.putExtra("gameName", gameName);
            game.putExtra("settingsJson", request.settingsJson);
            game.putExtra("hostLocale", request.locale);
            startGame(game, LiveMakerRunningGame.fingerprint(path, request.settingsJson));
        } catch (Exception | LinkageError e) {
            Log.e(TAG, "启动请求失败", e);
            String message = e instanceof LiveMakerLaunchRequest.InvalidRequest
                    ? ui.getString(LiveMakerHostUi.message(((LiveMakerLaunchRequest.InvalidRequest) e).reason))
                    : e.getMessage();
            if (message == null || message.isEmpty()) {
                message = ui.getString(R.string.launch_failed);
            }
            if (!gameName.isEmpty()) message = gameName + "\n\n" + message;
            new AlertDialog.Builder(ui)
                    .setTitle(R.string.launch_failed)
                    .setMessage(message)
                    .setPositiveButton(R.string.return_to_tyn, (d, w) -> finish())
                    .setOnCancelListener(d -> finish())
                    .show();
        }
    }

    private static String resolveGameArchive(String gameDir, Context ui) throws Exception {
        byte[] payload = NativeScene.findGameArchive(gameDir.getBytes(StandardCharsets.UTF_8));
        if (payload == null) {
            throw new IllegalArgumentException(ui.getString(R.string.unreadable_directory));
        }
        JSONObject json = new JSONObject(new String(payload, StandardCharsets.UTF_8));
        if (json.has("error")) {
            throw new IllegalArgumentException(
                    ui.getString(R.string.unreadable_directory) + "\n\n" + json.optString("error"));
        }
        String archivePath = json.optString("path", "");
        if (archivePath.isEmpty()) {
            throw new IllegalArgumentException(ui.getString(R.string.unreadable_directory));
        }
        return archivePath;
    }

    /**
     * The game process reads its parameters while starting, so a changed request needs a new
     * process. Saves and virtual thumbnails are persisted immediately as they change.
     */
    private void startGame(Intent game, String fingerprint) {
        File record = new File(getFilesDir(), "running-launch");
        int pid = gamePid();
        LiveMakerRunningGame.Action action = LiveMakerRunningGame.decide(pid != 0, read(record), fingerprint);
        Log.i(TAG, "launch action=" + action);
        if (action == LiveMakerRunningGame.Action.RESUME) {
            startActivity(game.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            finish();
            return;
        }
        try {
            Files.write(record.toPath(), fingerprint.getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            Log.w(TAG, "无法记录本次启动参数", e);
            record.delete();
        }
        game.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
        if (action == LiveMakerRunningGame.Action.RESTART) {
            android.os.Process.killProcess(pid);
        }
        startWhenGone(game, pid, 100);
    }

    private void startWhenGone(Intent game, int pid, int attempts) {
        if (isFinishing() || isDestroyed()) return;
        if (pid != 0 && attempts > 0 && gamePid() == pid) {
            new Handler(Looper.getMainLooper()).postDelayed(() -> startWhenGone(game, pid, attempts - 1), 30);
            return;
        }
        startActivity(game);
        finish();
    }

    private int gamePid() {
        List<ActivityManager.RunningAppProcessInfo> processes =
                ((ActivityManager) getSystemService(ACTIVITY_SERVICE)).getRunningAppProcesses();
        if (processes != null) {
            for (ActivityManager.RunningAppProcessInfo process : processes) {
                if ((getPackageName() + ":game").equals(process.processName)) return process.pid;
            }
        }
        return 0;
    }

    private static String read(File file) {
        try {
            return new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8);
        } catch (IOException e) {
            return null;
        }
    }
}
