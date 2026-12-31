using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Section(Grid Body, StackPanel Actions, Button? Export, StackPanel Alerts);
    private sealed record RemovalResult(string Message, InfoBarSeverity Severity, int Source, string Registration);
    private sealed class Filters
    {
        public string Query = "";
        public string? Identity;
        public bool Latest;
        public int Source, Method, Sort, Category, Page;
    }

    private readonly List<Section> sections = [];
    private readonly Filters[] filters = [new(), new(), new()];
    private int current, revision;
    private ulong generationShown;
    private TextBox? search;
    private TaskCompletionSource<bool>? activeJob;
    private RemovalResult? removalResult;
    private bool mayStop, stopping, exporting, preparingRemoval, reviewing;
    private string jobName = "";
    private TextBlock? progress;

    private static string Text(JsonElement row, string key) => row.GetProperty(key).ToString();
    private static bool Flag(JsonElement row, string key) => row.GetProperty(key).GetBoolean();
    private static string When(JsonElement row, string key) => row.GetProperty(key).ValueKind == JsonValueKind.String
        ? $"{row.GetProperty(key).GetDateTimeOffset().UtcDateTime:yyyy-MM-dd HH:mm:ss} UTC" : "Not reported";
    private static string Bytes(JsonElement value)
    {
        if (value.ValueKind != JsonValueKind.Number) return "";
        double amount = value.GetUInt64();
        string[] units = ["B", "KiB", "MiB", "GiB", "TiB"];
        int unit = 0;
        while (amount >= 1024 && unit < units.Length - 1) { amount /= 1024; unit++; }
        return $"{amount:0.##} {units[unit]}";
    }

    private static TextBlock Note(string text) => new()
    {
        Text = text, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true
    };

    private static StackPanel Stack(params UIElement[] children)
    {
        var stack = new StackPanel { Spacing = 8 };
        foreach (var child in children) stack.Children.Add(child);
        return stack;
    }

    private static StackPanel Line(params UIElement[] children)
    {
        var line = Stack(children);
        line.Orientation = Orientation.Horizontal;
        return line;
    }

    private static Grid Columns(params FrameworkElement[] children)
    {
        var grid = new Grid { ColumnSpacing = 12 };
        foreach (var child in children)
        {
            Grid.SetColumn(child, grid.ColumnDefinitions.Count);
            grid.ColumnDefinitions.Add(new());
            grid.Children.Add(child);
        }
        return grid;
    }

    private static Grid Below(FrameworkElement top, FrameworkElement content)
    {
        var grid = new Grid { RowSpacing = 10 };
        grid.RowDefinitions.Add(new() { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new());
        Grid.SetRow(content, 1);
        grid.Children.Add(top);
        grid.Children.Add(content);
        return grid;
    }

    private void BuildPages()
    {
        CanClosePreviewAsync = MayCloseAsync;
        AddAccelerator(VirtualKey.F5, VirtualKeyModifiers.None, async () => await GuardAsync(ScanAsync));
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control, () =>
        {
            search?.Focus(FocusState.Keyboard);
            search?.SelectAll();
        });
        AddAccelerator(VirtualKey.Escape, VirtualKeyModifiers.None, () =>
        {
            if (search != null) search.Text = "";
        });
        Register("Installed apps", "\uE71D", "inventory");
        Register("History", "\uE81C", "history");
        Register("Leftovers", "\uE8B7", "review");
        Register("Sources", "\uE9D5", null);
    }

    private void Register(string name, string icon, string? kind)
    {
        int index = sections.Count;
        var body = new Grid();
        var actions = Line();
        Button? export = null;
        if (kind != null)
        {
            export = ActionButton($"Export {kind}…", () => ExportAsync(kind));
            export.Visibility = Visibility.Collapsed;
            actions.Children.Add(export);
        }
        actions.Children.Add(ActionButton("Scan apps", ScanAsync, true));
        var alerts = Stack();
        sections.Add(new(body, actions, export, alerts));
        AddPage(name, icon, Below(new ScrollViewer { Content = alerts, MaxHeight = 134 }, body), () => ShowSectionAsync(index), actions);
    }

    private Task Navigate(int page)
    {
        GoTo(page);
        return Task.CompletedTask;
    }

    private async Task ShowSectionAsync(int index)
    {
        current = index;
        int token = ++revision;
        search = null;
        var section = sections[index];
        section.Body.Children.Clear();
        section.Alerts.Children.Clear();
        section.Actions.Visibility = ShowIf(activeJob == null);
        if (section.Export != null) section.Export.Visibility = Visibility.Collapsed;
        if (activeJob != null)
        {
            progress = Note(stopping ? "Stopping…" : "Working…");
            var task = Stack(Line(new ProgressRing { IsActive = true, Width = 22, Height = 22 }, Heading(jobName)), progress);
            if (mayStop && !stopping) task.Children.Add(ActionButton("Stop scan", StopAsync));
            else if (!mayStop) task.Children.Add(Note("Complete any Windows prompts. Keep this window open until the request finishes."));
            section.Body.Children.Add(new ScrollViewer { Content = Card(task) });
            return;
        }
        section.Body.Children.Add(new ProgressRing { IsActive = true });
        JsonElement status;
        try { status = await CallAsync(new { op = "status" }); }
        finally { if (token == revision) section.Body.Children.Clear(); }
        if (token != revision) return;
        generationShown = status.GetProperty("generation").GetUInt64();
        bool scanned = status.GetProperty("scanned").ValueKind == JsonValueKind.String;
        reviewing = Flag(status, "reviewing");
        if (section.Export != null)
            section.Export.Visibility = ShowIf(index switch { 0 => scanned, 1 => status.GetProperty("records").GetInt32() > 0, _ => reviewing });
        var blocked = Text(status, "blocked");
        if (blocked.Length > 0)
            section.Alerts.Children.Add(new InfoBar { IsOpen = true, IsClosable = false, Severity = InfoBarSeverity.Error, Message = blocked });
        if (removalResult is { } result)
        {
            var notice = new InfoBar
            {
                IsOpen = true, Title = "Last removal request", Severity = result.Severity, Message = result.Message,
                ActionButton = ActionButton("View history", () => SourceView(1, result.Source, result.Registration))
            };
            notice.CloseButtonClick += (_, _) => removalResult = null;
            section.Alerts.Children.Add(notice);
        }
        if (index == 3) section.Body.Children.Add(Sources(status));
        else if (index == 0 && !scanned) section.Body.Children.Add(Welcome());
        else if (index == 2 && reviewing)
        {
            var review = await CallAsync(new { op = "folders" });
            if (token == revision) section.Body.Children.Add(Review(review, token));
        }
        else await BrowseAsync(index, status, token);
    }

    private ScrollViewer Welcome() => new()
    {
        Content = Stack(
            Card(Stack(Heading("See what’s installed"),
                Note("Scan desktop registrations and main Windows packages for this account. Review each product and its removal options before making a change."),
                Note("A scan saves a local comparison baseline. It never runs a registry uninstall command or starts an installer."),
                Line(ActionButton("Scan apps now", ScanAsync, true), ActionButton("View sources", () => Navigate(3))))),
            Card(Stack(Heading("After an uninstall"),
                Note("Scan again to detect missing registrations. You can then review possible leftover folders without opening files or deleting anything."),
                ActionButton("View history", () => Navigate(1)))))
    };

    private ScrollViewer Sources(JsonElement status)
    {
        var list = Stack(Card(Note("Only complete scans update a source’s baseline. Portable programs and other accounts are outside this inventory. "
            + "Registry views indicate where the registration was found, not the program’s architecture. The preview stores up to 1,000 actions and observations locally.")));
        int position = 0;
        foreach (var source in status.GetProperty("sources").EnumerateArray())
        {
            int sourceIndex = ++position;
            var coverage = source.GetProperty("coverage");
            var entry = Stack(Heading(Text(source, "label")), Note(Text(source, "description")));
            var buttons = Line();
            if (coverage.ValueKind == JsonValueKind.Null) entry.Children.Add(Caption("Not scanned"));
            else
            {
                string error = Text(coverage, "error");
                string result = Flag(source, "complete") ? "Complete" : error.Length > 0 ? "Unavailable" : "Partial";
                entry.Children.Add(Note($"{result}   ·   {Text(coverage, "count")} listed   ·   {Text(coverage, "skipped")} skipped"));
                if (coverage.GetProperty("skipped").GetInt32() > 0)
                    entry.Children.Add(Note("Unreadable, invalid or duplicate rows were skipped. The previous complete baseline is retained."));
                if (error.Length > 0) entry.Children.Add(Note(error));
                if (coverage.GetProperty("count").GetInt32() > 0)
                    buttons.Children.Add(ActionButton("Browse apps", () => SourceView(0, sourceIndex)));
                int missing = source.GetProperty("missing").GetInt32();
                int updates = source.GetProperty("updates").GetInt32();
                if (missing + updates > 0)
                {
                    entry.Children.Add(Note($"Latest scan in history: {missing} no longer listed  ·  {updates} updated or replaced."));
                    buttons.Children.Add(ActionButton("Review changes", () => SourceView(1, sourceIndex, latest: true)));
                }
            }
            if (source.GetProperty("records").GetInt32() > 0)
                buttons.Children.Add(ActionButton($"History ({Text(source, "records")})", () => SourceView(1, sourceIndex)));
            if (buttons.Children.Count > 0) entry.Children.Add(buttons);
            list.Children.Add(Card(entry));
        }
        return new ScrollViewer { Content = list };
    }

    private Task SourceView(int target, int source, string? identity = null, bool latest = false)
    {
        filters[target] = new Filters { Source = source, Identity = identity, Latest = latest };
        return Navigate(target);
    }

    private static ComboBox Picker(string name, int selected, IEnumerable<string> items)
    {
        var picker = new ComboBox { HorizontalAlignment = HorizontalAlignment.Stretch };
        AutomationProperties.SetName(picker, name);
        foreach (string label in items) picker.Items.Add(label);
        picker.SelectedIndex = selected;
        return picker;
    }

    private async Task BrowseAsync(int index, JsonElement status, int token)
    {
        var state = filters[index];
        if (status.GetProperty("scanned").ValueKind != JsonValueKind.String) state.Latest = false;
        var query = new TextBox { PlaceholderText = "Find a name, publisher, version, ID or location", Text = state.Query };
        AutomationProperties.SetName(query, index == 0 ? "Search installed apps" : "Search history");
        search = query;
        var toolbar = Stack();
        var results = new Grid();
        var source = status.GetProperty("sources").EnumerateArray().ToArray();
        var method = status.GetProperty("methods").EnumerateArray().ToArray();
        int request = 0;
        async Task LoadAsync(int page, bool debounce = false)
        {
            int id = ++request;
            if (debounce) await Task.Delay(180);
            if (token != revision || id != request) return;
            var rows = await CallAsync(new
            {
                op = index == 0 ? "apps" : "history", page, query = state.Query,
                source = state.Source > 0 ? Text(source[state.Source - 1], "id") : null,
                method = state.Method > 0 ? Text(method[state.Method - 1], "id") : null,
                sort = state.Sort, category = index == 2 ? 1 : state.Category, identity = state.Identity, latest = state.Latest
            });
            if (token != revision || id != request) return;
            state.Page = rows.GetProperty("page").GetInt32();
            results.Children.Clear();
            results.Children.Add(Results(index, status, rows, target => LoadAsync(target)));
        }

        query.TextChanged += async (_, _) =>
        {
            state.Query = query.Text;
            await GuardAsync(() => LoadAsync(0, true));
        };
        var sources = Picker("Registration source", state.Source, source.Select(s => Text(s, "label")).Prepend("All sources"));
        sources.SelectionChanged += async (_, _) => { state.Source = sources.SelectedIndex; await GuardAsync(() => LoadAsync(0)); };
        if (state.Identity != null)
        {
            sources.IsEnabled = false;
            toolbar.Children.Add(Row(new FontIcon { Glyph = "\uE71C" }, Label(state.Identity),
                ActionButton(index == 0 ? "All apps" : "All registrations", () => SourceView(index, 0))));
        }
        if (index == 0)
        {
            int packages = status.GetProperty("packaged").GetInt32();
            int desktop = status.GetProperty("count").GetInt32() - packages;
            var coverage = source.All(s => Flag(s, "complete")) ? "Sources" : "Incomplete sources";
            toolbar.Children.Add(Row(Label($"{desktop} desktop   ·   {packages} packaged"), Caption(When(status, "scanned")),
                ActionButton(coverage, () => Navigate(3))));
            var methods = Picker("Removal method", state.Method, method.Select(m => Text(m, "label")).Prepend("All methods"));
            var sort = Picker("Sort installed apps", state.Sort, new[] { "Name", "Largest first", "Newest first" });
            methods.SelectionChanged += async (_, _) => { state.Method = methods.SelectedIndex; await GuardAsync(() => LoadAsync(0)); };
            sort.SelectionChanged += async (_, _) => { state.Sort = sort.SelectedIndex; await GuardAsync(() => LoadAsync(0)); };
            toolbar.Children.Add(query);
            toolbar.Children.Add(Columns(sources, methods, sort));
        }
        else if (index == 1)
        {
            var category = state.Latest
                ? Picker("Change type", state.Category == 3 ? 2 : state.Category, new[] { "All changes", "No longer listed", "Updates and replacements" })
                : Picker("History type", state.Category, new[] { "All events", "No longer listed", "Requests and results", "Updates and replacements" });
            category.SelectionChanged += async (_, _) =>
            {
                state.Category = state.Latest && category.SelectedIndex == 2 ? 3 : category.SelectedIndex;
                await GuardAsync(() => LoadAsync(0));
            };
            toolbar.Children.Add(Note("Detection time is not proof of when or why a registration disappeared. Actions and installer results are recorded separately."));
            if (state.Latest)
            {
                toolbar.Children.Add(Row(new FontIcon { Glyph = "\uE81C" }, Label($"Latest scan  ·  {When(status, "scanned")}"),
                    ActionButton("All dates", () =>
                    {
                        state.Latest = false;
                        state.Page = 0;
                        return ShowSectionAsync(index);
                    })));
            }
            toolbar.Children.Add(query);
            toolbar.Children.Add(Columns(sources, category));
        }
        else
        {
            toolbar.Children.Add(Note(status.GetProperty("scanned").ValueKind == JsonValueKind.String
                ? "Select a missing app. Review checks only specific folders on local fixed drives. It reads metadata, not file contents, and never deletes anything."
                : "Scan apps in this session before checking folders. Previous observations alone do not establish that an app is still missing."));
            toolbar.Children.Add(Columns(query, sources));
        }
        sections[index].Body.Children.Add(Below(toolbar, results));
        await LoadAsync(state.Page);
    }

    private static ListView Choices(string name)
    {
        var list = new ListView { SelectionMode = ListViewSelectionMode.Single };
        AutomationProperties.SetName(list, name);
        return list;
    }

    private static void Choice(ListView list, string name, params string[] lines)
    {
        var content = Stack(Label(name));
        content.Spacing = 3;
        foreach (string line in lines)
            if (line.Length > 0) content.Children.Add(Caption(line));
        var row = new ListViewItem { Content = content, HorizontalContentAlignment = HorizontalAlignment.Stretch, Padding = new(10, 8, 10, 8) };
        AutomationProperties.SetName(row, name + " " + string.Join(" ", lines));
        ToolTipService.SetToolTip(row, string.Join("\n", lines.Prepend(name).Where(line => line.Length != 0)));
        list.Items.Add(row);
    }

    private FrameworkElement Results(int index, JsonElement status, JsonElement rows, Func<int, Task> load)
    {
        var items = rows.GetProperty("items").EnumerateArray().ToArray();
        var reset = ActionButton("Reset filters", () => { filters[index] = new(); return ShowSectionAsync(index); });
        if (items.Length == 0)
        {
            var empty = index switch
            {
                0 => "No matching apps. Check source coverage or reset your filters.",
                1 => "No matching events. Changes appear after a later scan or a removal request.",
                _ => "No matching missing registrations. Scan again after uninstalling an app."
            };
            return new ScrollViewer { Content = Card(Stack(Note(empty), reset)) };
        }
        int page = rows.GetProperty("page").GetInt32();
        int pages = rows.GetProperty("pages").GetInt32();
        var back = ActionButton("Previous", () => load(page - 1));
        var next = ActionButton("Next", () => load(page + 1));
        back.IsEnabled = page > 0;
        next.IsEnabled = page + 1 < pages;
        var counts = Caption($"{Text(rows, "count")} matches   ·   Page {page + 1} of {pages}");
        var list = Choices(index == 0 ? "Installed apps" : "Recorded changes");
        foreach (var item in items)
        {
            var info = item.GetProperty("info");
            var app = info.GetProperty("app");
            string version = Text(app, "version");
            string name = Text(app, "name");
            if (index == 0)
            {
                var estimate = filters[index].Sort == 2 ? Text(app, "installed") : Bytes(app.GetProperty("size"));
                Choice(list, name, string.Join("   ·   ", new[] { version, Text(app, "publisher") }.Where(x => x.Length != 0)),
                    string.Join("   ·   ", new[] { Text(info, "method"), estimate }.Where(x => x.Length != 0)));
            }
            else Choice(list, name, $"{Text(item, "event")}   ·   {Text(info, "source")}",
                string.Join("   ·   ", new[] { When(item, "at"), version }.Where(value => value.Length != 0)));
        }
        var detail = new ScrollViewer();
        list.SelectionChanged += (_, _) =>
        {
            if (list.SelectedIndex < 0) return;
            detail.Content = Details(index, status, items[list.SelectedIndex], rows.GetProperty("generation"));
            detail.ChangeView(null, 0, null, true);
        };
        list.SelectedIndex = 0;
        return Below(Row(Line(back, next), counts, reset), Columns(list, detail));
    }

    private Border Details(int index, JsonElement status, JsonElement item, JsonElement generation)
    {
        var info = item.GetProperty("info");
        var app = info.GetProperty("app");
        string name = Text(app, "name");
        var title = Heading(name);
        title.TextWrapping = TextWrapping.Wrap;
        var body = Stack(title, Caption(Text(info, "source")));
        var key = item.GetProperty("index").GetInt32();
        int sourceIndex = Array.FindIndex(status.GetProperty("sources").EnumerateArray().ToArray(), s =>
            Text(s, "id") == Text(app, "source")) + 1;
        if (index != 0)
        {
            body.Children.Add(Label(Text(item, "event")));
            string exit = Text(item, "exit");
            body.Children.Add(Note(When(item, "at") + (exit.Length == 0 ? "" :
                $"   ·   Exit {exit} (0x{item.GetProperty("exit").GetUInt32():X8})")));
            body.Children.Add(Note(Text(item, "detail")));
            if (item.GetProperty("current") is { ValueKind: JsonValueKind.Object } live)
            {
                body.Children.Add(Note($"Current scan: {Text(live, "name")}   ·   {Text(live, "version")}"));
                body.Children.Add(ActionButton("Current registration", () => SourceView(0, sourceIndex, Text(app, "id"))));
            }
            if (Flag(item, "missing"))
            {
                if (Flag(item, "ready"))
                    body.Children.Add(ActionButton("Review folders…", () => ReviewAsync(name, key, generation), true));
                else body.Children.Add(Stack(Note(Text(item, "blocker")), ActionButton("Check sources", () => Navigate(3))));
            }
        }
        foreach (var (keyName, label) in new[] { ("version", "Version"), ("publisher", "Publisher"), ("id", "Registration ID"),
            ("package", "Package"), ("installed", "Reported install date"), ("location", "Recorded location") })
        {
            string value = Text(app, keyName);
            if (value.Length != 0) body.Children.Add(Stack(Caption(label), Note(value)));
        }
        string size = Bytes(app.GetProperty("size"));
        if (size.Length > 0) body.Children.Add(Note($"Estimated size: {size}"));
        body.Children.Add(Line(ActionButton("Copy name", () => CopyAsync(name)),
            ActionButton("Copy details", () => CopyAsync(Text(info, "summary")))));
        if (index != 1 || filters[1].Identity == null)
        {
            body.Children.Add(ActionButton("Registration history", () => SourceView(1, sourceIndex, Text(app, "id"))));
        }
        if (index != 0) return Card(body);
        body.Children.Add(Heading(Text(info, "method")));
        body.Children.Add(Note(Text(info, "help")));
        if (Text(status, "blocked").Length > 0) return Card(body);
        body.Children.Add(ActionButton("Installed apps settings…", () => RemovalAsync(key, generation, true)));
        if (!Flag(item, "complete")) body.Children.Add(Note("This source is incomplete. Scan again before direct removal."));
        if (Flag(item, "direct"))
        {
            body.Children.Add(ActionButton("Review uninstall…", () => RemovalAsync(key, generation, false)));
        }
        return Card(body);
    }

    private async Task RemovalAsync(int index, JsonElement generation, bool settings)
    {
        if (activeJob != null || exporting || preparingRemoval || hostClosing || hostCheckingClose || hostDialog) return;
        int token = revision;
        preparingRemoval = true;
        JsonElement check, ticket;
        try
        {
            check = await CallAsync(new { op = "prepare", index, generation, settings });
            ticket = check.GetProperty("ticket");
            if (token != revision || !await ConfirmRemovalAsync(check, settings))
            {
                await CallAsync(new { op = "discard", ticket });
                return;
            }
        }
        finally { preparingRemoval = false; }
        await RunAsync(new { op = "remove", ticket, approved = true, acknowledged = !settings },
            settings ? "Opening Windows Settings" : "Checking the reviewed registration", false,
            registration: check.GetProperty("info").GetProperty("app"));
    }

    private async Task<bool> ConfirmRemovalAsync(JsonElement check, bool settings)
    {
        if (hostClosing || hostCheckingClose || hostDialog || exporting || activeJob != null) return false;
        var info = check.GetProperty("info");
        var app = info.GetProperty("app");
        var name = Text(app, "name");
        var body = Stack(Note($"{name}   ·   {Text(app, "version")}\n{Text(app, "publisher")}\n{Text(info, "source")}"),
            Note($"Registration ID: {Text(app, "id")}"));
        if (Text(app, "package") is { Length: > 0 } package) body.Children.Add(Note($"Package: {package}"));
        body.Children.Add(Note(Text(check, "help")));
        if (reviewing) body.Children.Add(Note("This request clears the current folder review. Export it first if you need to keep it."));
        var prompt = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme,
            Title = settings ? "Open Installed apps?" : "Uninstall this exact app?",
            Content = new ScrollViewer { MaxHeight = 335, Content = body }, IsPrimaryButtonEnabled = settings,
            PrimaryButtonText = settings ? "Open Settings" : "Uninstall now",
            CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
        };
        var consent = new CheckBox { Content = new TextBlock { Text = "I want to uninstall this app and understand that Windows may remove its data.",
            TextWrapping = TextWrapping.Wrap } };
        if (settings) body.Children.Add(ActionButton("Copy app name", () => CopyAsync(name)));
        else
        {
            body.Children.Add(Note("Save work, close the app and back up your files. Removal can erase app data and require a restart. This cannot be undone here."));
            AutomationProperties.SetName(consent, $"I want to uninstall {name}");
            consent.Checked += (_, _) => prompt.IsPrimaryButtonEnabled = true;
            consent.Unchecked += (_, _) => prompt.IsPrimaryButtonEnabled = false;
            body.Children.Add(consent);
        }
        hostDialog = true;
        try { return await prompt.ShowAsync() == ContentDialogResult.Primary && (settings || consent.IsChecked == true); }
        finally { hostDialog = false; }
    }

    private async Task ReviewAsync(string name, int index, JsonElement generation)
    {
        if (activeJob != null || preparingRemoval || exporting || hostCheckingClose) return;
        var detail = $"Check exact app folders for {name}. Only metadata is read, up to 2,000 entries and four levels deep. Results are not proof of ownership.";
        if (reviewing) detail += "\n\nThis will replace your current folder review. Export it first if you want to keep it.";
        if (!await ConfirmAsync("Review possible leftovers?", detail, "Review")) return;
        await RunAsync(new { op = "review", index, generation, approved = true }, "Reviewing folders", true, true);
    }

    private Grid Review(JsonElement response, int token)
    {
        var data = response.GetProperty("data");
        var folders = data.GetProperty("folders").EnumerateArray().ToArray();
        var generation = response.GetProperty("generation");
        var clear = ActionButton("Choose another app", async () =>
        {
            if (exporting || preparingRemoval || activeJob != null || token != revision) return;
            await CallAsync(new { op = "clear", generation });
            await ShowSectionAsync(current);
        });
        var summary = Stack(Row(new FontIcon { Glyph = "\uE8B7" }, Label(Text(data.GetProperty("app"), "name")), clear),
            Caption($"Inventory {When(data, "inventory_time")}   ·   Reviewed {When(data, "checked")}"),
            Note("Candidates can contain personal or shared data. Explorer opens folders only. No files are opened or deleted."));
        if (data.GetProperty("skipped").GetInt32() > 0 || Flag(data, "limited"))
            summary.Children.Add(Note($"{Text(data, "skipped")} inaccessible, offline or redirected entries skipped." +
                (Flag(data, "limited") ? " Depth or entry limit reached." : "")));
        if (folders.Length == 0)
            return Below(summary, Card(Note("No matching unshared folders were found. Other files may exist elsewhere.")));
        var choices = Choices("Possible leftover folders");
        Choice(choices, "All reviewed folders", $"{folders.Length} folders  ·  {Text(data, "count")} files  ·  {Bytes(data.GetProperty("bytes"))}");
        foreach (var folder in folders)
            Choice(choices, Text(folder, "path"), Text(folder, "basis"), $"{Text(folder, "count")} files  ·  {Bytes(folder.GetProperty("bytes"))}");
        var query = new TextBox { PlaceholderText = "Filter candidate paths" };
        AutomationProperties.SetName(query, "Filter candidate paths");
        search = query;
        var sorting = Picker("Order candidates", 0, new[] { "Largest first", "Newest first", "Path" });
        summary.Children.Add(Row(sorting, query, ActionButton("Reset", () =>
        {
            sorting.SelectedIndex = 0;
            query.Text = "";
            choices.SelectedIndex = 0;
            return Task.CompletedTask;
        })));
        var details = new Grid();
        int revisionId = 0;
        async Task OpenAsync(int folder, int? file)
        {
            if (token != revision || activeJob != null || preparingRemoval || exporting || hostCheckingClose) return;
            await CallAsync(new { op = "open", generation, folder, file });
            Notify("Folder sent to File Explorer.");
        }
        async Task ShowFilesAsync(int targetPage, bool debounce = false)
        {
            int request = ++revisionId;
            if (debounce) await Task.Delay(160);
            if (token != revision || request != revisionId) return;
            if (choices.SelectedIndex < 0) return;
            int? selectedFolder = choices.SelectedIndex == 0 ? null : choices.SelectedIndex - 1;
            var results = await CallAsync(new { op = "files", generation, folder = selectedFolder, page = targetPage,
                query = query.Text, sort = sorting.SelectedIndex });
            if (token != revision || request != revisionId) return;
            details.Children.Clear();
            var body = Stack();
            if (selectedFolder is int selectedIndex)
            {
                var folder = folders[selectedIndex];
                var path = Text(folder, "path");
                body.Children.Add(Card(Stack(Note(path), Note(Text(folder, "basis")),
                    Line(ActionButton("Open folder", () => OpenAsync(selectedIndex, null)),
                        ActionButton("Copy path", () => CopyAsync(path))))));
            }
            var page = results.GetProperty("page").GetInt32();
            var pages = results.GetProperty("pages").GetInt32();
            body.Children.Add(Label($"{Text(results, "count")} matching files  ·  {Bytes(results.GetProperty("bytes"))}"));
            if (pages > 1)
            {
                var previous = ActionButton("Previous", () => ShowFilesAsync(page - 1));
                var next = ActionButton("Next", () => ShowFilesAsync(page + 1));
                previous.IsEnabled = page > 0;
                next.IsEnabled = page + 1 < pages;
                body.Children.Add(Line(previous, Caption($"{page + 1} / {pages}"), next));
            }
            if (pages == 0) body.Children.Add(Note("No candidate files match this selection."));
            foreach (var item in results.GetProperty("items").EnumerateArray())
            {
                int folder = item.GetProperty("folder").GetInt32();
                int file = item.GetProperty("file").GetInt32();
                string path = Text(item, "path");
                var copy = ActionButton("Copy path", () => CopyAsync(path));
                var open = ActionButton("Show folder", () => OpenAsync(folder, file));
                copy.Content = Row(new FontIcon { Glyph = "\uE8C8", FontSize = 16 },
                    new TextBlock
                    {
                        Text = selectedFolder.HasValue ? Path.GetRelativePath(Text(folders[folder], "path"), path) : path,
                        TextWrapping = TextWrapping.Wrap
                    }, new Grid());
                copy.Style = StyleFor("SubtleButtonStyle");
                copy.HorizontalContentAlignment = HorizontalAlignment.Stretch;
                copy.HorizontalAlignment = HorizontalAlignment.Stretch;
                ToolTipService.SetToolTip(copy, $"Copy path\n{path}");
                AutomationProperties.SetName(copy, $"Copy path of {Path.GetFileName(path)}");
                AutomationProperties.SetName(open, $"Show folder for {Path.GetFileName(path)}");
                body.Children.Add(Card(Stack(copy,
                    Note($"{Bytes(item.GetProperty("bytes"))}   ·   {When(item, "modified")}"), open)));
            }
            details.Children.Add(new ScrollViewer { Content = body });
        }
        choices.SelectionChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0));
        query.TextChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0, true));
        sorting.SelectionChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0));
        choices.SelectedIndex = 0;
        return Below(summary, Columns(choices, details));
    }

    private Task CopyAsync(string text)
    {
        var data = new DataPackage();
        data.SetText(text);
        if (!Clipboard.SetContentWithOptions(data, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false }))
            throw new InvalidOperationException("Could not set the clipboard. Try again.");
        Notify("Copied to the clipboard.");
        return Task.CompletedTask;
    }

    private async Task ExportAsync(string kind)
    {
        if (activeJob != null || preparingRemoval || exporting || hostCheckingClose || hostDialog) return;
        var generation = generationShown;
        exporting = true;
        try
        {
            if (await OpenFolderAsync() is not string path) return;
            if (hostClosing || hostDialog || generation != generationShown) return;
            var prefix = kind switch { "inventory" => "Installed-apps", "history" => "Uninstall-history", _ => "Leftover-review" };
            var name = new TextBox { Header = "New report file name", Text = $"{prefix}-{DateTime.UtcNow:yyyyMMdd-HHmmss}.json", MaxLength = 180 };
            var prompt = new ContentDialog
            {
                XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme,
                Title = $"Export the entire {kind}?", PrimaryButtonText = "Export", CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close,
                Content = new ScrollViewer { MaxHeight = 300, Content = Stack(
                    Note("Filters do not limit this export. It may contain private app names, IDs, paths and timestamps."),
                    Note(path), name, Note("Use a new JSON file name. Existing files are never replaced.")) }
            };
            name.TextChanged += (_, _) => prompt.IsPrimaryButtonEnabled =
                name.Text.Length > 5 && name.Text.EndsWith(".json", StringComparison.OrdinalIgnoreCase);
            hostDialog = true;
            try { if (await prompt.ShowAsync() != ContentDialogResult.Primary) return; }
            finally { hostDialog = false; }
            var file = await CallAsync(new { op = "export", kind, path, name = name.Text, generation, approved = true });
            Notify($"Saved {file}", InfoBarSeverity.Success);
        }
        finally { exporting = false; }
    }

    private async Task ScanAsync()
    {
        if (activeJob != null || exporting || preparingRemoval || hostCheckingClose || hostDialog) return;
        if (reviewing && !await ConfirmAsync("Replace the current folder review?",
            "A completed scan clears the in-memory review. Export it first if you need to keep it.", "Scan apps")) return;
        await RunAsync(new { op = "scan" }, "Scanning installed apps", true);
    }

    private async Task RunAsync(object command, string title, bool cancelable, bool review = false, JsonElement? registration = null)
    {
        if (activeJob != null || exporting || preparingRemoval || hostCheckingClose || hostClosing) return;
        int origin = current;
        jobName = title;
        mayStop = cancelable;
        stopping = false;
        var completion = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var elapsed = System.Diagnostics.Stopwatch.StartNew();
        activeJob = completion;
        bool finished = false, safeToClose = false;
        var severity = InfoBarSeverity.Informational;
        string message = "";
        try
        {
            await ShowSectionAsync(current);
            await CallAsync(command);
            while (true)
            {
                await Task.Delay(220);
                var result = await CallAsync(new { op = "poll" });
                message = Text(result, "message");
                if (Flag(result, "done"))
                {
                    finished = true;
                    var status = result.GetProperty("status");
                    var sources = status.GetProperty("sources").EnumerateArray().ToArray();
                    string outcome = Text(result, "event");
                    safeToClose = Text(status, "blocked").Length == 0 && outcome is not ("Failed" or "Changed" or "Restart");
                    int incomplete = sources.Count(s => s.GetProperty("coverage").ValueKind == JsonValueKind.Object && !Flag(s, "complete"));
                    if (!review && incomplete > 0)
                    {
                        message += $" {incomplete} sources incomplete. Review Sources for details.";
                        severity = InfoBarSeverity.Warning;
                    }
                    if (registration is { } app)
                    {
                        severity = outcome switch
                        {
                            "Failed" => InfoBarSeverity.Error,
                            "Restart" or "Changed" => InfoBarSeverity.Warning,
                            _ => severity
                        };
                        int source = Array.FindIndex(sources, s => Text(s, "id") == Text(app, "source")) + 1;
                        removalResult = new(message, severity, source, Text(app, "id"));
                        message = "";
                    }
                    break;
                }
                if (progress != null && !stopping) progress.Text = $"{message}  ·  {elapsed.Elapsed.TotalSeconds:N0} s";
            }
        }
        catch (PreviewException error) when (stopping && error.Message == "Scan cancelled")
        {
            safeToClose = true;
            message = "Scan cancelled. The last completed results are unchanged.";
        }
        finally
        {
            activeJob = null;
            progress = null;
            try
            {
                if (finished && review && current == origin && current != 2) GoTo(2);
                else await ShowSectionAsync(current);
            }
            finally { completion.TrySetResult(safeToClose); }
        }
        if (message.Length != 0) Notify(message, severity);
    }

    private async Task StopAsync()
    {
        if (activeJob == null || !mayStop || stopping) return;
        stopping = true;
        if (progress != null) progress.Text = "Stopping…";
        try { await CallAsync(new { op = "stop" }); }
        catch
        {
            stopping = false;
            throw;
        }
    }

    private async Task<bool> MayCloseAsync()
    {
        if (exporting || preparingRemoval) { Notify("Finish the current action first."); return false; }
        if (activeJob is not { } job) return true;
        if (!mayStop)
        {
            if (!await ConfirmAsync("Close after Windows finishes?",
                "Complete any Windows prompts. Uninstall will wait for the request and recheck. It will stay open if you need to review a problem or restart.",
                "Wait and close")) return false;
        }
        else if (!stopping && !await ConfirmAsync("Stop the scan?", "Wait for the current check to stop before closing Uninstall.", "Stop and close")) return false;
        if (activeJob == job && mayStop) await StopAsync();
        return await job.Task && activeJob == null;
    }
}
