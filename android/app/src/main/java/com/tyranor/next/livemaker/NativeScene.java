package com.tyranor.next.livemaker;

final class NativeScene {
    static {
        System.loadLibrary("livemaker_android");
    }

    private NativeScene() {}

    // Configures the host-private save root (filesDir/games/<GAME_KEY>/userdata) so
    // GetSaveCaption / ListSaveCaption never touch the read-only game directory.
    static native void setSaveDir(byte[] saveDir);
    // Resolves and validates the LiveMaker archive inside folder; returns {"path":"..."} or {"error":"..."}.
    static native byte[] findGameArchive(byte[] folder);
    // Folder and member names use standard UTF-8, including non-BMP characters.
    // UTF-8 JSON array of dialogue advances, choices, and text form actions.
    static native byte[] evaluate(byte[] folder, byte[] history);
    // Returns the active cached scene when unchanged, or opens a fresh session.
    static native byte[] currentScene(byte[] folder);
    // Advances the active session by a single JSON-encoded Input action (no 4096-step cap).
    static native byte[] step(byte[] folder, byte[] input);
    // Serializes the active VM runtime state (or a GameSave resume-target snapshot when saveSlot >= 0).
    static native byte[] snapshot(int saveSlot);
    // Restores a serialized VmSnapshot as the active session and returns its Scene JSON.
    static native byte[] restoreSnapshot(byte[] folder, byte[] snapshot);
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
