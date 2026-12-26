package com.vela.terminal;

import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CompletionInfo;
import android.view.inputmethod.CorrectionInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.KeyEvent;

/** 软键盘输入桥：commitText/composing 直送 pty；删除键转 DEL。 */
public class TermInputConnection extends BaseInputConnection {
    private final VelTermView view;

    public TermInputConnection(VelTermView targetView, boolean fullEditor) {
        super(targetView, fullEditor);
        view = targetView;
    }

    @Override public boolean commitText(CharSequence text, int newCursorPosition) {
        if (text != null && text.length() > 0) view.sendKeys(text.toString());
        return true;
    }

    @Override public boolean setComposingText(CharSequence text, int newCursorPosition) {
        // 组合期间也实时上屏发送（简单做法：每段组合文本整体发送一次）
        if (text != null && text.length() > 0) view.sendKeys(text.toString());
        return true;
    }

    @Override public boolean deleteSurroundingText(int beforeLength, int afterLength) {
        for (int i = 0; i < beforeLength; i++) view.sendKeys("\u007f");
        return true;
    }

    @Override public boolean sendKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            int kc = event.getKeyCode();
            switch (kc) {
                case KeyEvent.KEYCODE_DEL: view.sendKeys("\u007f"); return true;
                case KeyEvent.KEYCODE_ENTER: view.sendKeys("\r"); return true;
                case KeyEvent.KEYCODE_SPACE: view.sendKeys(" "); return true;
                case KeyEvent.KEYCODE_DPAD_UP: view.sendKeys("\u001b[A"); return true;
                case KeyEvent.KEYCODE_DPAD_DOWN: view.sendKeys("\u001b[B"); return true;
                case KeyEvent.KEYCODE_DPAD_LEFT: view.sendKeys("\u001b[D"); return true;
                case KeyEvent.KEYCODE_DPAD_RIGHT: view.sendKeys("\u001b[C"); return true;
            }
            // 部分 IME 走 key event 送字符
            int uni = event.getUnicodeChar(event.getMetaState());
            if (uni > 0) { view.sendKeys(new String(Character.toChars(uni))); return true; }
        }
        return true; // 吃掉，避免默认路径乱插字符
    }

    @Override public boolean performEditorAction(int actionCode) {
        view.sendKeys("\r");
        return true;
    }

    @Override public boolean finishComposingText() { return true; }
    @Override public boolean beginBatchEdit() { return true; }
    @Override public boolean endBatchEdit() { return true; }
}
