#!/bin/bash
# VelaTerminal v0.9.25 build: Java + Kotlin (Appine VtView 栈) + AAR 依赖 + native libvelavt.so
set -e
SDK=/workspace/android-sdk
BT=$SDK/build-tools/35.0.0
AJ=$SDK/platforms/android-34/android.jar
APP=/workspace/android-terminal
WORK=$APP/build
KOTLINC=/workspace/tools/kotlinc/bin/kotlinc
AARS=/workspace/tools/aars
rm -rf $WORK && mkdir -p $WORK/classes $WORK/apk $WORK/kout $WORK/jout $WORK/reslibs

# 0. native: libvelavt.so（velavt_jni.c + velavt_impl.c 最小 VT，替代 vt.c+libghostty-vt）
mkdir -p $APP/app/src/main/jniLibs/arm64-v8a
NDK_CC=$(ls /workspace/android-sdk/ndk/*/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang 2>/dev/null | head -1)
if [ -n "$NDK_CC" ] && { [ ! -f $APP/app/src/main/jniLibs/arm64-v8a/libvelavt.so ] || [ $APP/app/src/main/jni/velavt_impl.c -nt $APP/app/src/main/jniLibs/arm64-v8a/libvelavt.so ]; }; then
  echo BUILDING libvelavt.so
  $NDK_CC -shared -O2 -std=c11 -fvisibility=hidden \
    -I$APP/app/src/main/jni \
    $APP/app/src/main/jni/velavt_jni.c $APP/app/src/main/jni/velavt_impl.c \
    -llog -ljnigraphics -o $APP/app/src/main/jniLibs/arm64-v8a/libvelavt.so || exit 1
fi

# 1. compile app resources
$BT/aapt2 compile --dir $APP/app/src/main/res -o $WORK/res.zip

# 2. aar 资源逐个编译（版本已去重）+ classes.jar 解包
i=0
RES_ARGS=()
CP_ARGS=()
for aar in $AARS/*.aar; do
  i=$((i+1))
  d=$WORK/reslibs/$i
  mkdir -p $d
  unzip -q -o "$aar" -d $d "res/*" "classes.jar" 2>/dev/null || true
  # material 1.12 的 SearchView styleable 与 appcompat 冲突（本项目不用 material SearchView），剔除
  if [ "$aar" = "$AARS/material-1.12.0.aar" ] && [ -f $d/res/values/values.xml ]; then
    python3 - "$d/res/values/values.xml" <<'PYEOF'
import sys,re
p=sys.argv[1]; s=open(p,encoding='utf-8').read()
s2=re.sub(r'\n?[ \t]*<declare-styleable name="SearchView">.*?</declare-styleable>\n?', '\n', s, flags=re.S)
open(p,'w',encoding='utf-8').write(s2)
PYEOF
  fi
  if [ -d $d/res ]; then
    $BT/aapt2 compile --dir $d/res -o $d/res.zip
    RES_ARGS+=("$d/res.zip")
  fi
  [ -f $d/classes.jar ] && CP_ARGS+=("$d/classes.jar")
done
CP="$AJ:$(IFS=:; echo "${CP_ARGS[*]}"):$AARS/annotation-1.8.1.jar:$AARS/annotation-jvm-1.8.1.jar:$AARS/lifecycle-common-2.6.2.jar"

# 2.5 收集各库包名（classes.jar 不含 R，需在主 link 时用 --extra-packages 生成）
LIB_PKGS=$(python3 - <<'PYEOF'
import glob, re, zipfile
pkgs=[]
for a in sorted(glob.glob('/workspace/tools/aars/*.aar')):
    try:
        m=zipfile.ZipFile(a).read('AndroidManifest.xml').decode('utf-8', 'ignore')
        p=re.search(r'package="([^"]+)"', m)
        if p and p.group(1) not in pkgs and p.group(1) != 'com.vela.terminal':
            pkgs.append(p.group(1))
    except Exception: pass
print(' '.join(pkgs))
PYEOF
)

# 3. link resources + manifest（--java 生成 app R，--extra-packages 生成各库 R）
$BT/aapt2 link -o $WORK/base.apk -I $AJ --manifest $APP/app/src/main/AndroidManifest.xml \
  --java $WORK/gen --auto-add-overlay \
  $(for p in $LIB_PKGS; do echo --extra-packages $p; done) \
  $WORK/res.zip "${RES_ARGS[@]}"

# 4. javac（app 源码 + 各库 R.java）
javac -encoding UTF-8 -source 8 -target 8 -classpath "$CP" -d $WORK/classes \
  $(find $WORK/gen -name 'R.java') \
  $(find $APP/app/src/main/java -name '*.java')

# 5. kotlinc（javac 产物也在 classpath，供 Kotlin 引用 Java 类）
$KOTLINC -jvm-target 1.8 -classpath "$CP:$WORK/classes" -d $WORK/kout \
  $(find $APP/app/src/main/java -name '*.kt') 1>&2

# 6. dex：R8 全量收缩 → 单 classes.dex（多 dex 分片在某些设备加载不全导致 CNFE）
find $WORK/classes -name '*.class' > $WORK/r8in.txt
find $WORK/kout -name '*.class' >> $WORK/r8in.txt
echo /workspace/tools/kotlinc/lib/kotlin-stdlib.jar >> $WORK/r8in.txt
echo $(IFS=:; echo "${CP_ARGS[*]}") | tr ':' '\n' | grep -v '^$' >> $WORK/r8in.txt
java -Xmx3g -cp /workspace/tools/r8.jar com.android.tools.r8.R8 \
  --release --min-api 24 --lib $AJ \
  --pg-conf $APP/rules.pro \
  --output $WORK/apk @$WORK/r8in.txt 1>&2

# 7. native lib + assets into apk
mkdir -p $WORK/apk/lib/arm64-v8a $WORK/apk/assets
cp $APP/app/src/main/jniLibs/arm64-v8a/*.so $WORK/apk/lib/arm64-v8a/
cp $APP/app/src/main/assets/rootfs.tar.gz $WORK/apk/assets/
[ -f $APP/app/src/main/assets/alpine.tar.gz ] && cp $APP/app/src/main/assets/alpine.tar.gz $WORK/apk/assets/
[ -f $APP/app/src/main/assets/gsh.elf ] && cp $APP/app/src/main/assets/gsh.elf $WORK/apk/assets/

# 8. add dex into base.apk
cd $WORK/apk && zip -q $WORK/base.apk classes*.dex lib/arm64-v8a/*.so assets/*

# 9. align + sign（固定 keystore：签名稳定，可覆盖安装）
$BT/zipalign -f 4 $WORK/base.apk $WORK/vela-aligned.apk
KS=$APP/vela.keystore
$BT/apksigner sign --ks $KS --ks-pass pass:vela123 --out $APP/VelaTerminal-debug.apk $WORK/vela-aligned.apk
cp $APP/VelaTerminal-debug.apk $APP/VelaTerminal-v0.9.25.apk
echo APK_OK $APP/VelaTerminal-debug.apk
