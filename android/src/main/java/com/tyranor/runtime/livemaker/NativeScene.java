package com.tyranor.runtime.livemaker;

final class NativeScene {
    static {
        System.loadLibrary("livemaker_android");
    }

    private NativeScene() {}

    // Folder and member names use standard UTF-8, including non-BMP characters.
    // UTF-8 JSON array of dialogue advances, choices, and text form actions.
    static native byte[] evaluate(byte[] folder, byte[] history);
    static native void clearSession();
    static native byte[] asset(byte[] folder, byte[] member);
    // Packed ARGB pixels after the width and height.
    // frame selects the display frame of a multi-frame GAL; 0 is the poster.
    static native int[] pixels(byte[] folder, byte[] member, int frame);
    // UTF-8 JSON: {"save_path": "...", "slots": [{"slot": 49, "caption": "..."}]}.
    // An empty save path probes <folder>/save.dat and <folder>/全CG存档/save.dat.
    static native byte[] inspectSave(byte[] folder, byte[] savePath);
    // Starts the cached session from a decoded native save slot (variables are
    // imported, then target script.lsb:line starts) and returns scene JSON
    // identical to evaluate(); later evaluate() calls continue from it.
    static native byte[] jumpSave(byte[] folder, byte[] savePath, int slot, byte[] target);
}
