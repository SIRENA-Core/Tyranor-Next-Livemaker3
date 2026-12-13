package com.tyranor.runtime.livemaker;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.util.Base64;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Process-wide virtual image store backing LiveNovel's {@code SaveScreen} / {@code CopyFile}.
 *
 * <p>LiveNovel scripts can save the current screen into a virtual GAL file. Three namespaces are
 * used: {@code mem:} (memory only, dropped at exit), {@code save:} (belongs to save data) and
 * {@code runimage\} (the game's runtime image root). The host captures the previously displayed
 * stage into a bitmap instead of encoding a real GAL, so the store maps normalized names to
 * decoded bitmaps and only {@code save:} entries are persisted as PNG under
 * {@code <game>/livemaker-saves/native-assets/} for the next launch.
 *
 * <p>All methods are safe to call from the UI thread (capture/copy) and from the artwork worker
 * ({@link StageView.Content#load}). The cache is a small access-ordered LRU so a long session
 * cannot grow without bound; evicted {@code save:} entries are lazily reloaded from disk.
 */
final class VirtualAssets {
    private static final String TAG = "LiveMakerRuntime";
    private static final String MEM_PREFIX = "mem:";
    private static final String SAVE_PREFIX = "save:";
    private static final String RUNIMAGE_PREFIX = "runimage/";
    private static final long MEMORY_LIMIT = 32L * 1024 * 1024;
    private static final int ENTRY_LIMIT = 64;
    static final int MAX_EDGE = 1920;
    /** Longest Base64 name we are willing to use as a persisted file name. */
    private static final int FILE_NAME_LIMIT = 120;
    private static final String PNG = ".png";

    private static final Object LOCK = new Object();
    private static final LinkedHashMap<String, Bitmap> entries =
            new LinkedHashMap<>(16, 0.75f, true);
    private static long memoryBytes;
    private static File directory;
    private static String rootPath;

    private VirtualAssets() {}

    /** Points the store at a game folder and restores the previous session's save screenshots. */
    static void init(File game) {
        if (game == null) return;
        File assetDirectory = new File(new File(game, "livemaker-saves"), "native-assets");
        String path = game.getAbsolutePath();
        synchronized (LOCK) {
            if (path.equals(rootPath)) return;
            entries.clear();
            memoryBytes = 0;
            rootPath = path;
            directory = assetDirectory;
        }
        File[] files = assetDirectory.listFiles();
        if (files == null) return;
        for (File file : files) {
            if (file == null || !file.isFile()) continue;
            String name = decodeName(file.getName());
            if (name == null || !name.startsWith(SAVE_PREFIX)) continue;
            Bitmap bitmap = BitmapFactory.decodeFile(file.getPath());
            if (bitmap == null) {
                Log.w(TAG, "Unable to decode persisted virtual asset " + file.getName());
                continue;
            }
            synchronized (LOCK) {
                put(name, bitmap);
            }
        }
    }

    /** Normalizes separators and ASCII case the way VF member names are normalized. */
    static String normalize(String name) {
        if (name == null) return "";
        String value = name.trim();
        while (value.startsWith("./")) value = value.substring(2);
        StringBuilder out = new StringBuilder(value.length());
        for (int index = 0; index < value.length(); index++) {
            char c = value.charAt(index);
            if (c == '\\') {
                out.append('/');
            } else if (c >= 'A' && c <= 'Z') {
                out.append((char) (c + ('a' - 'A')));
            } else {
                out.append(c);
            }
        }
        return out.toString();
    }

    /** True for names that are served from this store instead of the game archive. */
    static boolean isVirtual(String name) {
        String key = normalize(name);
        return key.startsWith(MEM_PREFIX)
                || key.startsWith(SAVE_PREFIX)
                || key.startsWith(RUNIMAGE_PREFIX);
    }

    /**
     * Archive path for a prefixed name that has no stored bitmap, or null. This game's battle
     * scripts reference the runtime image root explicitly ({@code runimage\グラフィック\...}),
     * so the prefix is stripped before falling back to the archive.
     */
    static String archiveFallback(String name) {
        String key = normalize(name);
        if (key.startsWith(RUNIMAGE_PREFIX)) {
            return key.substring(RUNIMAGE_PREFIX.length());
        }
        return null;
    }

    /** Returns the bitmap stored under {@code name}, loading a persisted {@code save:} entry. */
    static Bitmap get(String name) {
        String key = normalize(name);
        if (key.isEmpty()) return null;
        synchronized (LOCK) {
            Bitmap bitmap = entries.get(key);
            if (bitmap != null) return bitmap;
            if (key.startsWith(SAVE_PREFIX)) {
                File file = fileFor(key);
                if (file != null && file.isFile()) {
                    Bitmap restored = BitmapFactory.decodeFile(file.getPath());
                    if (restored != null) {
                        put(key, restored);
                        return restored;
                    }
                    Log.w(TAG, "Unable to decode persisted virtual asset " + file.getName());
                }
            }
            return null;
        }
    }

    /**
     * Resolves target capture dimensions. A zero width or height preserves the source aspect
     * ratio when the other dimension is specified, or keeps the source dimension when both are 0.
     * Dimensions above {@link #MAX_EDGE} are clamped proportionally.
     */
    static int[] scaledDimensions(int sourceWidth, int sourceHeight, int width, int height) {
        if (sourceWidth <= 0 || sourceHeight <= 0) return null;
        int targetWidth;
        int targetHeight;
        if (width > 0 && height > 0) {
            targetWidth = width;
            targetHeight = height;
        } else if (width > 0) {
            targetWidth = width;
            targetHeight = Math.max(1, Math.round((float) width * sourceHeight / sourceWidth));
        } else if (height > 0) {
            targetHeight = height;
            targetWidth = Math.max(1, Math.round((float) height * sourceWidth / sourceHeight));
        } else {
            targetWidth = sourceWidth;
            targetHeight = sourceHeight;
        }
        int largest = Math.max(targetWidth, targetHeight);
        if (largest > MAX_EDGE) {
            float factor = (float) MAX_EDGE / largest;
            targetWidth = Math.max(1, Math.round(targetWidth * factor));
            targetHeight = Math.max(1, Math.round(targetHeight * factor));
        }
        return new int[] { targetWidth, targetHeight };
    }

    /** Scales {@code bitmap} according to {@code SaveScreen} width/height semantics when needed. */
    static Bitmap scale(Bitmap bitmap, int width, int height) {
        if (bitmap == null) return null;
        int[] target = scaledDimensions(bitmap.getWidth(), bitmap.getHeight(), width, height);
        if (target == null) return bitmap;
        if (target[0] == bitmap.getWidth() && target[1] == bitmap.getHeight()) return bitmap;
        return Bitmap.createScaledBitmap(bitmap, target[0], target[1], true);
    }

    /** Stores a capture, scaling to requested {@code SaveScreen} dimensions if needed. */
    static void store(String name, Bitmap bitmap, int width, int height) {
        if (bitmap == null) return;
        store(name, scale(bitmap, width, height));
    }

    /** Stores a capture, persisting {@code save:} entries as PNG. */
    static void store(String name, Bitmap bitmap) {
        if (bitmap == null) return;
        String key = normalize(name);
        if (key.isEmpty()) return;
        synchronized (LOCK) {
            put(key, bitmap);
        }
        if (key.startsWith(SAVE_PREFIX)) persist(key, bitmap);
    }

    /** Applies a {@code CopyFile} request between virtual files. */
    static boolean copy(String from, String to) {
        Bitmap bitmap = get(from);
        if (bitmap == null) {
            Log.w(TAG, "CopyFile source is unavailable: " + from);
            return false;
        }
        store(to, bitmap);
        return true;
    }

    private static void put(String key, Bitmap bitmap) {
        Bitmap previous = entries.put(key, bitmap);
        memoryBytes += bitmap.getByteCount() - (previous == null ? 0 : previous.getByteCount());
        while ((memoryBytes > MEMORY_LIMIT || entries.size() > ENTRY_LIMIT) && entries.size() > 1) {
            Iterator<Map.Entry<String, Bitmap>> iterator = entries.entrySet().iterator();
            if (!iterator.hasNext()) break;
            Map.Entry<String, Bitmap> eldest = iterator.next();
            iterator.remove();
            memoryBytes -= eldest.getValue().getByteCount();
        }
    }

    private static void persist(String key, Bitmap bitmap) {
        String fileName = encodeName(key);
        if (fileName == null) return;
        File target;
        File temporary;
        synchronized (LOCK) {
            if (directory == null) return;
            target = new File(directory, fileName);
            temporary = new File(directory, fileName + ".tmp");
        }
        boolean completed = false;
        try {
            File parent = target.getParentFile();
            if (parent != null && !parent.isDirectory() && !parent.mkdirs()) {
                Log.w(TAG, "Unable to create virtual asset folder " + parent);
                return;
            }
            FileOutputStream output = new FileOutputStream(temporary);
            try {
                completed = bitmap.compress(Bitmap.CompressFormat.PNG, 100, output);
            } finally {
                output.close();
            }
            if (!completed) {
                Log.w(TAG, "Unable to encode virtual asset " + key);
                return;
            }
            if (!temporary.renameTo(target)) {
                target.delete();
                completed = temporary.renameTo(target);
            }
        } catch (IOException | RuntimeException error) {
            Log.w(TAG, "Unable to persist virtual asset " + key, error);
        } finally {
            if (!completed) temporary.delete();
        }
    }

    /** Persisted file name encodes the normalized virtual name so startup can restore it. */
    private static String encodeName(String key) {
        byte[] bytes = key.getBytes(StandardCharsets.UTF_8);
        String encoded = Base64.encodeToString(bytes, Base64.URL_SAFE | Base64.NO_WRAP);
        if (encoded.length() > FILE_NAME_LIMIT) return null;
        return encoded + PNG;
    }

    private static String decodeName(String fileName) {
        if (fileName == null || !fileName.endsWith(PNG)) return null;
        try {
            byte[] bytes = Base64.decode(fileName.substring(0, fileName.length() - PNG.length()),
                    Base64.URL_SAFE | Base64.NO_WRAP);
            String name = new String(bytes, StandardCharsets.UTF_8);
            return normalize(name);
        } catch (IllegalArgumentException error) {
            return null;
        }
    }

    private static File fileFor(String key) {
        String fileName = encodeName(key);
        synchronized (LOCK) {
            return fileName == null || directory == null ? null : new File(directory, fileName);
        }
    }
}
