package com.tyranor.next.livemaker;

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
 * Persisted {@code save:} thumbnails are stored under the host's private userdata directory
 * ({@code <saveDir>/native-assets/}), keeping the game directory read-only.
 */
final class VirtualAssets {
    private static final String TAG = "TYN-LiveMaker";
    private static final String MEM_PREFIX = "mem:";
    private static final String SAVE_PREFIX = "save:";
    private static final String RUNIMAGE_PREFIX = "runimage/";
    private static final long MEMORY_LIMIT = 32L * 1024 * 1024;
    private static final int ENTRY_LIMIT = 64;
    static final int MAX_EDGE = 1920;
    private static final int FILE_NAME_LIMIT = 120;
    private static final String PNG = ".png";

    private static final Object LOCK = new Object();
    private static final LinkedHashMap<String, Bitmap> entries =
            new LinkedHashMap<>(16, 0.75f, true);
    private static long memoryBytes;
    private static File directory;
    private static String rootPath;

    private VirtualAssets() {}

    /** Points the store at the host's private userdata folder and restores saved screenshots. */
    static void init(File saveDir) {
        if (saveDir == null) return;
        File assetDirectory = new File(saveDir, "native-assets");
        String path = saveDir.getAbsolutePath();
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

    static boolean isVirtual(String name) {
        String key = normalize(name);
        return key.startsWith(MEM_PREFIX)
                || key.startsWith(SAVE_PREFIX)
                || key.startsWith(RUNIMAGE_PREFIX);
    }

    static String archiveFallback(String name) {
        String key = normalize(name);
        if (key.startsWith(RUNIMAGE_PREFIX)) {
            return key.substring(RUNIMAGE_PREFIX.length());
        }
        return null;
    }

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

    static Bitmap scale(Bitmap bitmap, int width, int height) {
        if (bitmap == null) return null;
        int[] target = scaledDimensions(bitmap.getWidth(), bitmap.getHeight(), width, height);
        if (target == null) return bitmap;
        if (target[0] == bitmap.getWidth() && target[1] == bitmap.getHeight()) return bitmap;
        return Bitmap.createScaledBitmap(bitmap, target[0], target[1], true);
    }

    static void store(String name, Bitmap bitmap, int width, int height) {
        if (bitmap == null) return;
        store(name, scale(bitmap, width, height));
    }

    static void store(String name, Bitmap bitmap) {
        if (bitmap == null) return;
        String key = normalize(name);
        if (key.isEmpty()) return;
        synchronized (LOCK) {
            put(key, bitmap);
        }
        if (key.startsWith(SAVE_PREFIX)) persist(key, bitmap);
    }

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
