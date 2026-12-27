#!/bin/bash
set -e
SDK=/workspace/android-sdk
BT=$SDK/build-tools/35.0.0
AJ=$SDK/platforms/android-34/android.jar
APP=/workspace/android-terminal
WORK=$APP/build
rm -rf $WORK && mkdir -p $WORK/classes $WORK/apk

# 1. compile resources
$BT/aapt2 compile --dir $APP/app/src/main/res -o $WORK/res.zip
# 2. link resources + manifest
$BT/aapt2 link -o $WORK/base.apk -I $AJ --manifest $APP/app/src/main/AndroidManifest.xml \
  --java $WORK/gen $WORK/res.zip --auto-add-overlay
# 3. javac
javac -encoding UTF-8 -source 8 -target 8 -classpath $AJ -d $WORK/classes \
  $WORK/gen/com/vela/terminal/R.java \
  $(find $APP/app/src/main/java -name '*.java')
# 4. dex
$BT/d8 --release --lib $AJ --output $WORK/apk $(find $WORK/classes -name '*.class')
# 5. copy native lib + assets into apk structure
mkdir -p $WORK/apk/lib/arm64-v8a $WORK/apk/assets
cp $APP/app/src/main/jniLibs/arm64-v8a/*.so $WORK/apk/lib/arm64-v8a/
cp $APP/app/src/main/assets/gsh.elf $WORK/apk/assets/ 2>/dev/null || true
cp $APP/app/src/main/assets/rootfs.tar.gz $WORK/apk/assets/
cp $APP/app/src/main/assets/alpine.tar.gz $WORK/apk/assets/ 2>/dev/null
# 6. add dex + resources into base.apk
cd $WORK/apk && zip -q $WORK/base.apk classes.dex lib/arm64-v8a/*.so assets/*
# 7. align + sign（固定 keystore：签名稳定，可覆盖安装）
$BT/zipalign -f 4 $WORK/base.apk $WORK/vela-aligned.apk
KS=$APP/vela.keystore
if [ ! -f $KS ]; then
  keytool -genkeypair -keystore $KS -alias vela -storepass vela123 -keypass vela123 \
    -dname "CN=Vela" -keyalg RSA -keysize 2048 -validity 10000 2>/dev/null
fi
$BT/apksigner sign --ks $KS --ks-pass pass:vela123 --out $APP/VelaTerminal-debug.apk $WORK/vela-aligned.apk
echo APK_OK $APP/VelaTerminal-debug.apk
