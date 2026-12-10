#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <stdio.h>
#include <stddef.h>
#include <string.h>

// 对齐 Go tray：U+200B 标记行按涨红跌绿着色，并用制表位对齐各列。
// gpui-tray 用 initWithTitle: 建项，打开菜单时再强制 setAttributedTitle，避免样式丢失。

static IMP etfOriginalSetTitle = NULL;
static IMP etfOriginalInit = NULL;
static int etfApplyingColor = 0;
static int etfMenuObserverInstalled = 0;

static void etfColorKInPremium(NSMutableAttributedString *attr, NSString *premium, NSUInteger premStart, NSFont *digits) {
	NSRange spaceK = [premium rangeOfString:@" K"];
	if (spaceK.location == NSNotFound || spaceK.location + 2 >= premium.length) {
		return;
	}
	NSString *kToken = [premium substringFromIndex:spaceK.location + 1];
	if (![kToken hasPrefix:@"K"] || [kToken isEqualToString:@"K—"]) {
		return;
	}
	double kValue = 0;
	const char *kutf8 = kToken.UTF8String;
	if (kutf8 == NULL || sscanf(kutf8, "K%lf", &kValue) != 1) {
		return;
	}
	NSColor *color = nil;
	if (kValue < 20.0) {
		color = [NSColor systemRedColor];
	} else if (kValue > 80.0) {
		color = [NSColor systemGreenColor];
	}
	if (color == nil) {
		return;
	}
	NSRange kRange = NSMakeRange(premStart + spaceK.location + 1, kToken.length);
	[attr addAttribute:NSForegroundColorAttributeName value:color range:kRange];
	[attr addAttribute:NSFontAttributeName value:digits range:kRange];
}

static NSAttributedString *etfColoredTitle(NSString *shown) {
	NSMutableAttributedString *attr = [[NSMutableAttributedString alloc] initWithString:shown];
	NSUInteger len = shown.length;
	if (len == 0) {
		return attr;
	}
	NSFont *font = [NSFont menuFontOfSize:0];
	if (font == nil) {
		font = [NSFont systemFontOfSize:[NSFont systemFontSize]];
	}
	[attr addAttribute:NSFontAttributeName value:font range:NSMakeRange(0, len)];
	[attr addAttribute:NSForegroundColorAttributeName value:[NSColor labelColor] range:NSMakeRange(0, len)];

	NSRange tab = [shown rangeOfString:@"\t" options:NSBackwardsSearch];
	if (tab.location == NSNotFound || tab.location + 1 >= len) {
		return attr;
	}
	NSRange firstTab = [shown rangeOfString:@"\t"];
	NSRange pctRange = NSMakeRange(tab.location + 1, len - (tab.location + 1));
	NSString *pct = [shown substringWithRange:pctRange];
	NSFont *digits = [NSFont monospacedDigitSystemFontOfSize:font.pointSize weight:NSFontWeightRegular];
	if (digits == nil) {
		digits = font;
	}
	NSDictionary *textAttrs = @{NSFontAttributeName: font};
	NSDictionary *pctAttrs = @{NSFontAttributeName: digits};
	BOOL quoteRow = firstTab.location != tab.location;
	NSMutableParagraphStyle *style = [[NSMutableParagraphStyle alloc] init];
	[style setAlignment:NSTextAlignmentLeft];
	[style setLineBreakMode:NSLineBreakByClipping];
	if (quoteRow) {
		// 与 Go tray 一致：名称左、溢价/K 居中、涨跌幅右贴菜单缘；样本不要留多余宽度。
		NSString *sampleName = @"10  中证红利";
		NSString *samplePrem = @"+100.00% K100.0";
		NSString *samplePct = @"+12.34%";
		CGFloat nameWidth = ceil([sampleName sizeWithAttributes:textAttrs].width);
		NSString *left = [shown substringToIndex:firstTab.location];
		CGFloat actualName = ceil([left sizeWithAttributes:textAttrs].width);
		if (actualName > nameWidth) {
			nameWidth = actualName;
		}
		CGFloat premWidth = ceil([samplePrem sizeWithAttributes:pctAttrs].width);
		NSString *premium = [shown substringWithRange:NSMakeRange(firstTab.location + 1, tab.location - firstTab.location - 1)];
		CGFloat actualPrem = ceil([premium sizeWithAttributes:pctAttrs].width);
		if (actualPrem > premWidth) {
			premWidth = actualPrem;
		}
		CGFloat pctWidth = ceil([samplePct sizeWithAttributes:pctAttrs].width);
		CGFloat actualPct = ceil([pct sizeWithAttributes:pctAttrs].width);
		if (actualPct > pctWidth) {
			pctWidth = actualPct;
		}
		CGFloat gap = 12;
		CGFloat right = nameWidth + gap + premWidth + gap + pctWidth;
		CGFloat center = (nameWidth + (right - pctWidth)) / 2.0;
		NSTextTab *mid = [[NSTextTab alloc] initWithTextAlignment:NSTextAlignmentCenter location:center options:@{}];
		NSTextTab *end = [[NSTextTab alloc] initWithTextAlignment:NSTextAlignmentRight location:right options:@{}];
		[style setTabStops:@[mid, end]];
		if (premium.length > 0) {
			NSUInteger premStart = firstTab.location + 1;
			[attr addAttribute:NSFontAttributeName value:digits range:NSMakeRange(premStart, premium.length)];
			etfColorKInPremium(attr, premium, premStart, digits);
		}
	} else {
		NSString *samplePrefix = @"恒生科技";
		NSString *samplePct = @"+12.34%";
		CGFloat prefixWidth = ceil([samplePrefix sizeWithAttributes:textAttrs].width);
		CGFloat pctWidth = ceil([samplePct sizeWithAttributes:pctAttrs].width);
		NSString *prefix = [shown substringToIndex:tab.location];
		CGFloat actualPrefix = ceil([prefix sizeWithAttributes:textAttrs].width);
		CGFloat actualPct = ceil([pct sizeWithAttributes:pctAttrs].width);
		if (actualPrefix > prefixWidth) {
			prefixWidth = actualPrefix;
		}
		if (actualPct > pctWidth) {
			pctWidth = actualPct;
		}
		CGFloat location = prefixWidth + 16 + pctWidth;
		NSTextTab *stop = [[NSTextTab alloc] initWithTextAlignment:NSTextAlignmentRight location:location options:@{}];
		[style setTabStops:[NSArray arrayWithObject:stop]];
	}
	[attr addAttribute:NSParagraphStyleAttributeName value:style range:NSMakeRange(0, len)];
	if ([pct containsString:@"%"]) {
		double value = 0;
		const char *utf8 = pct.UTF8String;
		if (utf8 != NULL) {
			sscanf(utf8, "%lf", &value);
		}
		NSColor *color = nil;
		if (value > 0) {
			color = [NSColor systemRedColor];
		} else if (value < 0) {
			color = [NSColor systemGreenColor];
		}
		if (color != nil) {
			[attr addAttribute:NSForegroundColorAttributeName value:color range:pctRange];
		}
		[attr addAttribute:NSFontAttributeName value:digits range:pctRange];
	}
	return attr;
}

static NSString *etfPlainTitle(NSMenuItem *item) {
	NSAttributedString *attr = item.attributedTitle;
	if (attr != nil && attr.length > 0) {
		return attr.string;
	}
	return item.title;
}

static const void *etfURLKey = &etfURLKey;

static NSString *etfShownTitle(NSString *title) {
	if (title == nil) {
		return nil;
	}
	if (![title hasPrefix:@"\u200b"]) {
		return title;
	}
	NSString *rest = [title substringFromIndex:1];
	NSRange mark = [rest rangeOfString:@"\u200b"];
	if (mark.location != NSNotFound && mark.location > 0) {
		NSString *maybeURL = [rest substringToIndex:mark.location];
		if ([maybeURL hasPrefix:@"http"]) {
			return [rest substringFromIndex:mark.location + 1];
		}
	}
	return rest;
}

static NSString *etfURLFromTitle(NSString *title) {
	if (title == nil || ![title hasPrefix:@"\u200b"]) {
		return nil;
	}
	NSString *rest = [title substringFromIndex:1];
	NSRange mark = [rest rangeOfString:@"\u200b"];
	if (mark.location == NSNotFound || mark.location == 0) {
		return nil;
	}
	NSString *maybeURL = [rest substringToIndex:mark.location];
	if (![maybeURL hasPrefix:@"http"]) {
		return nil;
	}
	return maybeURL;
}

static BOOL etfLooksLikeDataRow(NSString *title) {
	NSString *shown = etfShownTitle(title);
	if (shown == nil || shown.length == 0) {
		return NO;
	}
	if ([shown rangeOfString:@"\t"].location == NSNotFound) {
		return NO;
	}
	return [shown containsString:@"%"] || [shown containsString:@"—"];
}

static void etfApplyColorToItem(NSMenuItem *item) {
	if (item == nil || item.isSeparatorItem) {
		return;
	}
	NSString *title = etfPlainTitle(item);
	if (!etfLooksLikeDataRow(title)) {
		return;
	}
	NSString *shown = etfShownTitle(title);
	NSString *url = etfURLFromTitle(title);
	if (url == nil) {
		url = objc_getAssociatedObject(item, etfURLKey);
	}
	if (url != nil) {
		objc_setAssociatedObject(item, etfURLKey, url, OBJC_ASSOCIATION_COPY_NONATOMIC);
	}
	etfApplyingColor = 1;
	if (etfOriginalSetTitle != NULL) {
		((void (*)(id, SEL, NSString *))etfOriginalSetTitle)(item, @selector(setTitle:), shown);
	} else {
		[item setTitle:shown];
	}
	[item setAttributedTitle:etfColoredTitle(shown)];
	etfApplyingColor = 0;
}

static void etfColorMenu(NSMenu *menu) {
	if (menu == nil) {
		return;
	}
	for (NSMenuItem *item in menu.itemArray) {
		etfApplyColorToItem(item);
		if (item.submenu != nil) {
			etfColorMenu(item.submenu);
		}
	}
}

static void etfColoredSetTitle(id self, SEL _cmd, NSString *title) {
	if (etfApplyingColor || etfOriginalSetTitle == NULL) {
		if (etfOriginalSetTitle != NULL) {
			((void (*)(id, SEL, NSString *))etfOriginalSetTitle)(self, _cmd, title);
		}
		return;
	}
	if (!etfLooksLikeDataRow(title)) {
		((void (*)(id, SEL, NSString *))etfOriginalSetTitle)(self, _cmd, title);
		return;
	}
	NSString *shown = etfShownTitle(title);
	NSString *url = etfURLFromTitle(title);
	if (url != nil) {
		objc_setAssociatedObject(self, etfURLKey, url, OBJC_ASSOCIATION_COPY_NONATOMIC);
	}
	((void (*)(id, SEL, NSString *))etfOriginalSetTitle)(self, _cmd, shown);
	etfApplyingColor = 1;
	[(NSMenuItem *)self setAttributedTitle:etfColoredTitle(shown)];
	etfApplyingColor = 0;
}

static id etfColoredInit(id self, SEL _cmd, NSString *title, SEL action, NSString *key) {
	if (etfOriginalInit == NULL) {
		return self;
	}
	self = ((id (*)(id, SEL, NSString *, SEL, NSString *))etfOriginalInit)(self, _cmd, title, action, key);
	if (self != nil) {
		etfApplyColorToItem((NSMenuItem *)self);
	}
	return self;
}

static void etfBringToFront(void);

static BOOL etfIsOpenMainItem(NSMenuItem *item) {
	return item != nil && [item.title isEqualToString:@"打开主页面"];
}

static void etfOpenItemURL(NSMenuItem *item) {
	if (item == nil) {
		return;
	}
	NSString *url = objc_getAssociatedObject(item, etfURLKey);
	if (url == nil || url.length == 0) {
		return;
	}
	NSURL *target = [NSURL URLWithString:url];
	if (target == nil) {
		return;
	}
	// 立刻发起打开，不卡住菜单，也不再排到下一轮主队列。
	NSWorkspaceOpenConfiguration *config = [NSWorkspaceOpenConfiguration configuration];
	config.activates = YES;
	[[NSWorkspace sharedWorkspace] openURL:target configuration:config completionHandler:nil];
}

static void etfOnMenuWillOpen(NSNotification *note) {
	id object = note.object;
	if ([object isKindOfClass:[NSMenu class]]) {
		etfColorMenu((NSMenu *)object);
	}
}

static void etfInstallSetTitle(void) {
	if (etfOriginalSetTitle != NULL) {
		return;
	}
	Class cls = [NSMenuItem class];
	SEL sel = @selector(setTitle:);
	Method method = class_getInstanceMethod(cls, sel);
	if (method == NULL) {
		return;
	}
	IMP replacement = (IMP)etfColoredSetTitle;
	if (class_addMethod(cls, sel, replacement, method_getTypeEncoding(method))) {
		etfOriginalSetTitle = method_getImplementation(method);
		return;
	}
	etfOriginalSetTitle = method_setImplementation(method, replacement);
}

static void etfInstallInit(void) {
	if (etfOriginalInit != NULL) {
		return;
	}
	Class cls = [NSMenuItem class];
	SEL sel = @selector(initWithTitle:action:keyEquivalent:);
	Method method = class_getInstanceMethod(cls, sel);
	if (method == NULL) {
		return;
	}
	etfOriginalInit = method_setImplementation(method, (IMP)etfColoredInit);
}

static void etfInstallMenuObserver(void) {
	if (etfMenuObserverInstalled) {
		return;
	}
	etfMenuObserverInstalled = 1;
	NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
	[center addObserverForName:NSMenuDidBeginTrackingNotification
						object:nil
						 queue:[NSOperationQueue mainQueue]
				   usingBlock:^(NSNotification *note) {
					   etfOnMenuWillOpen(note);
				   }];
	// 部分系统状态栏菜单更早发出这个通知
	[center addObserverForName:NSMenuWillSendActionNotification
						object:nil
						 queue:nil
					usingBlock:^(NSNotification *note) {
						id object = note.object;
						if ([object isKindOfClass:[NSMenuItem class]]) {
							NSMenuItem *item = (NSMenuItem *)object;
							if (etfIsOpenMainItem(item)) {
								etfBringToFront();
							}
							etfOpenItemURL(item);
							return;
						}
						if ([object isKindOfClass:[NSMenu class]]) {
							etfOpenItemURL(((NSMenu *)object).highlightedItem);
						}
					}];
	[center addObserverForName:@"NSMenuWillOpenNotification"
						object:nil
						 queue:[NSOperationQueue mainQueue]
				   usingBlock:^(NSNotification *note) {
					   etfOnMenuWillOpen(note);
				   }];
}

void installMenuTitleColor(void) {
	etfInstallSetTitle();
	etfInstallInit();
	etfInstallMenuObserver();
}

// 无窗口时做附件应用，不出现在程序坞。
// 有窗口时使用 Go `appicon.go` 生成的 logo.png。

static NSImage *etfDockImage = nil;

@interface EtfDockIconView : NSView
@property(nonatomic, strong) NSImage *image;
@end

@implementation EtfDockIconView
- (BOOL)isOpaque {
	return NO;
}
- (void)drawRect:(NSRect)dirtyRect {
	(void)dirtyRect;
	if (self.image == nil) {
		return;
	}
	[[NSColor clearColor] setFill];
	NSRectFill(self.bounds);
	// 程序坞格子比普通图标大一圈，缩进后和旁边的图标对齐。
	CGFloat side = MIN(self.bounds.size.width, self.bounds.size.height) * 0.72;
	NSRect icon = NSMakeRect((self.bounds.size.width - side) / 2.0, (self.bounds.size.height - side) / 2.0, side, side);
	[self.image drawInRect:icon
				  fromRect:NSZeroRect
				 operation:NSCompositingOperationSourceOver
				  fraction:1.0
			respectFlipped:YES
					 hints:@{NSImageHintInterpolation: @(NSImageInterpolationHigh)}];
}
@end

void etfSetDockIconPNG(const unsigned char *data, size_t len) {
	if (data == NULL || len == 0) {
		return;
	}
	NSData *bytes = [NSData dataWithBytes:data length:len];
	NSImage *image = [[NSImage alloc] initWithData:bytes];
	if (image == nil) {
		return;
	}
	etfDockImage = image;
}

static void etfApplyDockIcon(NSApplication *app) {
	if (etfDockImage == nil) {
		return;
	}
	[app setApplicationIconImage:etfDockImage];
	NSDockTile *tile = app.dockTile;
	EtfDockIconView *view = [[EtfDockIconView alloc] initWithFrame:NSMakeRect(0, 0, tile.size.width, tile.size.height)];
	view.image = etfDockImage;
	tile.contentView = view;
	[tile display];
}

static void etfBringToFront(void) {
	NSApplication *app = NSApp;
	if (app == nil) {
		return;
	}
	[app setActivationPolicy:NSApplicationActivationPolicyRegular];
	[app activateIgnoringOtherApps:YES];
	NSMutableArray<NSWindow *> *candidates = [NSMutableArray array];
	NSWindow *target = nil;
	for (NSWindow *window in app.windows) {
		if (![window canBecomeKeyWindow]) {
			continue;
		}
		if ([window.title isEqualToString:@"10ETF"]) {
			[candidates addObject:window];
			if (target == nil) {
				target = window;
			}
			continue;
		}
		if (target == nil) {
			target = window;
		}
	}
	// 先把其它候选窗口抬起来，最后再 key 主窗口，避免重复点击时留在后面。
	for (NSWindow *window in candidates) {
		if (window != target) {
			[window orderFront:nil];
		}
	}
	[target makeKeyAndOrderFront:nil];
}

void etfActivateOtherInstance(void) {
	pid_t selfPid = [NSProcessInfo processInfo].processIdentifier;
	NSString *bundleID = [NSBundle mainBundle].bundleIdentifier;
	NSString *exec = [NSBundle mainBundle].executablePath;
	NSApplicationActivationOptions options = NSApplicationActivateAllWindows;
	for (NSRunningApplication *app in [NSWorkspace sharedWorkspace].runningApplications) {
		if (app.processIdentifier == selfPid) {
			continue;
		}
		BOOL sameBundle = bundleID.length > 0 && [app.bundleIdentifier isEqualToString:bundleID];
		BOOL sameExec = exec.length > 0 && [app.executableURL.path isEqualToString:exec];
		if (sameBundle || sameExec) {
			[app activateWithOptions:options];
		}
	}
}

void etfFocusMainWindow(void) {
	if ([NSThread isMainThread]) {
		etfBringToFront();
		return;
	}
	dispatch_async(dispatch_get_main_queue(), ^{
		etfBringToFront();
	});
}

void etfSetDockVisible(int visible) {
	if (![NSThread isMainThread]) {
		dispatch_async(dispatch_get_main_queue(), ^{
			etfSetDockVisible(visible);
		});
		return;
	}
	NSApplication *app = NSApp;
	if (app == nil) {
		return;
	}
	NSDockTile *tile = app.dockTile;
	if (visible) {
		[app setActivationPolicy:NSApplicationActivationPolicyRegular];
		etfApplyDockIcon(app);
		// gpui 打开窗口后可能重置图标，稍后再刷一次。
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.05 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
			etfApplyDockIcon(NSApp);
		});
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.25 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
			etfApplyDockIcon(NSApp);
		});
	} else {
		tile.contentView = nil;
		[tile display];
		[app setActivationPolicy:NSApplicationActivationPolicyAccessory];
	}
}

static void etfConfigureFolderPanel(NSOpenPanel *panel, NSString *startPath) {
	panel.canChooseFiles = NO;
	panel.canChooseDirectories = YES;
	panel.allowsMultipleSelection = NO;
	panel.canCreateDirectories = YES;
	panel.prompt = @"选择";
	panel.message = @"选择文件夹";
	if (startPath.length == 0) {
		return;
	}
	BOOL isDir = NO;
	NSString *dir = startPath;
	if ([[NSFileManager defaultManager] fileExistsAtPath:startPath isDirectory:&isDir] && !isDir) {
		dir = startPath.stringByDeletingLastPathComponent;
	}
	panel.directoryURL = [NSURL fileURLWithPath:dir];
}

static void etfActivateForPanel(void) {
	if (NSApp == nil) {
		return;
	}
	if (@available(macOS 14.0, *)) {
		[NSApp activate];
	} else {
		[NSApp activateIgnoringOtherApps:YES];
	}
}

typedef void (*EtfPickCallback)(const char *path, void *ctx);

// 页面请求跑在主线程上。这里只把窗口排进主队列，调用方立刻返回，避免和主线程互相等待。
void etfPickFolderAsync(const char *start, EtfPickCallback callback, void *ctx) {
	NSString *startPath = (start != NULL && start[0] != 0) ? [NSString stringWithUTF8String:start] : nil;
	dispatch_async(dispatch_get_main_queue(), ^{
		NSOpenPanel *panel = [NSOpenPanel openPanel];
		etfConfigureFolderPanel(panel, startPath);
		etfActivateForPanel();
		[panel beginWithCompletionHandler:^(NSModalResponse response) {
			const char *utf8 = NULL;
			if (response == NSModalResponseOK) {
				utf8 = panel.URL.path.UTF8String;
			}
			if (callback != NULL) {
				callback(utf8, ctx);
			}
		}];
	});
}
