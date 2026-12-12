# @author kongweiguang
# 保留 UniFFI 与 JNA 反射及 JNI 调用符号
-keep class com.sun.jna.** { *; }
# R8 的 implements 同时匹配继承关系，涵盖 Structure 子类与 Callback / Library 接口。
-keep class * implements com.sun.jna.** { *; }
-keep class uniffi.** { *; }
-keep class com.nndesk.mobile.core.** { *; }

# MobileLocalStore 的 name/valueOf 跨版本读写，枚举常量名属于持久化格式。
-keep enum com.nndesk.mobile.theme.NnDeskThemeMode { *; }
-keep enum com.nndesk.mobile.bridge.SessionInteractionMode { *; }
-keep enum com.nndesk.mobile.bridge.RelayStrategyUi { *; }

-dontwarn java.awt.**
