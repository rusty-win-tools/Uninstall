using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Section(Grid Body, Panel Actions, Button? Export, StackPanel Alerts);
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

    private static TextBlock Hint(string text)
    {
        var hint = Caption(text);
        hint.TextWrapping = TextWrapping.Wrap;
        hint.TextTrimming = TextTrimming.None;
        hint.VerticalAlignment = VerticalAlignment.Center;
        return hint;
    }

    private static StackPanel Detail(string primary, string secondary)
    {
        var title = RustyUi.Cell(primary);
        title.FontWeight = Microsoft.UI.Text.FontWeights.SemiBold;
        var content = Stack(title);
        content.Spacing = 2;
        if (secondary.Length > 0) content.Children.Add(RustyUi.Cell(secondary, muted: true));
        return content;
    }

    private static Border TableHead(Grid columns)
    {
        var header = RustyUi.Inset(columns);
        header.Padding = new(10, 6, 10, 6);
        return header;
    }

    private static ScrollViewer Inspector(FrameworkElement choices, FrameworkElement details, double leftWeight)
    {
        const double breakpoint = 810;
        var workspace = new ScrollViewer { Content = RustyUi.Pair(choices, details, breakpoint, leftWeight) };
        choices.Height = details.Height = 360;
        workspace.SizeChanged += (_, args) =>
        {
            bool stacked = args.NewSize.Width < breakpoint;
            var height = Math.Max(210, Math.Floor(args.NewSize.Height) - 2);
            choices.Height = stacked ? Math.Clamp(height * .54, 176, 290) : height;
            details.Height = stacked ? double.NaN : height;
        };
        return workspace;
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
        var actions = RustyUi.Toolbar();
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
            var task = Stack(RustyUi.Toolbar(new ProgressRing { IsActive = true, Width = 22, Height = 22 }, Heading(jobName)), progress);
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
        Content = Stack(RustyUi.Empty("\uE71D", "Start with a local scan",
            "Choose Scan apps (F5) to review desktop registrations and main Windows packages for this account. A scan never runs a registry uninstall command or starts an installer."),
            RustyUi.Pair(
                Card(Stack(Heading("Scan coverage"),
                    Hint("Complete sources establish a local comparison baseline. Check which registry views and packages are included."),
                    ActionButton("View sources", () => Navigate(3)))),
                Card(Stack(Heading("After an uninstall"),
                    Hint("Scan again to detect missing registrations, then review possible leftover folders without opening files or deleting anything."),
                    ActionButton("View history", () => Navigate(1)))), 640))
    };

    private ScrollViewer Sources(JsonElement status)
    {
        var list = Stack(Hint("Only complete scans update a source’s baseline. Portable programs and other accounts are outside this inventory. "
            + "Registry views indicate where the registration was found, not the program’s architecture. Up to 1,000 actions and observations are stored locally."));
        var cards = new List<FrameworkElement>();
        int position = 0;
        foreach (var source in status.GetProperty("sources").EnumerateArray())
        {
            int sourceIndex = ++position;
            var coverage = source.GetProperty("coverage");
            var label = Text(source, "label");
            var title = Heading(label);
            title.TextWrapping = TextWrapping.Wrap;
            var scanned = coverage.ValueKind == JsonValueKind.Object;
            var error = scanned ? Text(coverage, "error") : "";
            var result = !scanned ? "Not scanned" : Flag(source, "complete") ? "Complete" : error.Length > 0 ? "Unavailable" : "Partial";
            var entry = Stack(Row(new Grid(), title, RustyUi.Badge(result)), Hint(Text(source, "description")));
            var buttons = RustyUi.Toolbar();
            void Link(string text, Func<Task> activate)
            {
                var button = ActionButton(text, activate);
                AutomationProperties.SetName(button, $"{text} for {label}");
                buttons.Children.Add(button);
            }
            if (scanned)
            {
                var listed = coverage.GetProperty("count").GetInt32();
                var skipped = coverage.GetProperty("skipped").GetInt32();
                entry.Children.Add(RustyUi.Inset(RustyUi.Cells((Hint("Listed"), 1), (RustyUi.Cell($"{listed:N0}", numeric: true), 1),
                    (Hint("Skipped"), 1), (RustyUi.Cell($"{skipped:N0}", numeric: true), 1))));
                if (skipped > 0)
                    entry.Children.Add(Note("Unreadable, invalid or duplicate rows were skipped. The previous complete baseline is retained."));
                if (error.Length > 0) entry.Children.Add(Note(error));
                if (listed > 0) Link("Browse apps", () => SourceView(0, sourceIndex));
                int missing = source.GetProperty("missing").GetInt32();
                int updates = source.GetProperty("updates").GetInt32();
                if (missing + updates > 0)
                {
                    entry.Children.Add(Note($"Latest scan: {missing:N0} no longer listed  ·  {updates:N0} updated or replaced."));
                    Link("Review changes", () => SourceView(1, sourceIndex, latest: true));
                }
            }
            if (source.GetProperty("records").GetInt32() > 0)
                Link($"History ({Text(source, "records")})", () => SourceView(1, sourceIndex));
            if (buttons.Children.Count > 0) entry.Children.Add(buttons);
            cards.Add(Card(entry));
        }
        list.Children.Add(RustyUi.Tiles(cards, 325, 2));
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
        var query = new TextBox { PlaceholderText = "Find a name, publisher, version, ID or path", Text = state.Query };
        AutomationProperties.SetName(query, index switch { 0 => "Search installed apps", 1 => "Search history", _ => "Search missing registrations" });
        ToolTipService.SetToolTip(query, "Search by name, publisher, version, registration ID or location (Ctrl+F). Press Esc to clear.");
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
            toolbar.Children.Add(Row(new FontIcon { Glyph = "\uE71C" }, RustyUi.Cell(state.Identity),
                ActionButton(index == 0 ? "All apps" : "All registrations", () => SourceView(index, 0))));
        }
        if (index == 0)
        {
            int packages = status.GetProperty("packaged").GetInt32();
            int desktop = status.GetProperty("count").GetInt32() - packages;
            var coverage = source.All(s => Flag(s, "complete")) ? "Sources" : "Incomplete sources";
            toolbar.Children.Add(Row(RustyUi.Toolbar(RustyUi.Badge($"{desktop:N0} desktop"), RustyUi.Badge($"{packages:N0} packaged")),
                Hint($"Scanned {When(status, "scanned")}"), ActionButton(coverage, () => Navigate(3))));
            var methods = Picker("Removal method", state.Method, method.Select(m => Text(m, "label")).Prepend("All methods"));
            var sort = Picker("Sort installed apps", state.Sort, new[] { "Name", "Largest first", "Newest first" });
            methods.SelectionChanged += async (_, _) => { state.Method = methods.SelectedIndex; await GuardAsync(() => LoadAsync(0)); };
            sort.SelectionChanged += async (_, _) => { state.Sort = sort.SelectedIndex; await GuardAsync(() => LoadAsync(0)); };
            var choices = RustyUi.Cells((sources, 1.3), (methods, 1.12), (sort, 1));
            toolbar.Children.Add(RustyUi.Pair(query, choices, 845, .7));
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
            toolbar.Children.Add(Hint("Detection time is not proof of when or why a registration disappeared. Actions and installer results are recorded separately."));
            if (state.Latest)
            {
                toolbar.Children.Add(Row(new FontIcon { Glyph = "\uE81C" }, Hint($"Latest scan  ·  {When(status, "scanned")}"),
                    ActionButton("All dates", () =>
                    {
                        state.Latest = false;
                        state.Page = 0;
                        return ShowSectionAsync(index);
                    })));
            }
            toolbar.Children.Add(RustyUi.Pair(query, RustyUi.Cells((sources, 1), (category, 1)), 755, .86));
        }
        else
        {
            toolbar.Children.Add(Hint(status.GetProperty("scanned").ValueKind == JsonValueKind.String
                ? "Select a missing app. Review checks only specific folders on local fixed drives. It reads metadata, not file contents, and never deletes anything."
                : "Scan apps in this session before checking folders. Previous observations alone do not establish that an app is still missing."));
            toolbar.Children.Add(RustyUi.Cells((query, 1.9), (sources, 1)));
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

    private static void Choice(ListView list, Grid cells, string description)
    {
        var row = new ListViewItem
        {
            Content = cells, Style = StyleFor("ResultItem"), Padding = new(10, 7, 10, 7), Margin = new(0, 1, 0, 1)
        };
        AutomationProperties.SetName(row, description);
        ToolTipService.SetToolTip(row, description);
        list.Items.Add(row);
    }

    private Panel Pager(int page, int pages, Func<int, Task> load)
    {
        var back = ActionButton("Previous", () => load(page - 1));
        var next = ActionButton("Next", () => load(page + 1));
        back.IsEnabled = page > 0;
        next.IsEnabled = page + 1 < pages;
        var controls = RustyUi.Toolbar(back, RustyUi.Badge($"{page + 1:N0} / {pages:N0}"), next);
        controls.Visibility = ShowIf(pages > 1);
        return controls;
    }

    private FrameworkElement Results(int index, JsonElement status, JsonElement rows, Func<int, Task> load)
    {
        var items = rows.GetProperty("items").EnumerateArray().ToArray();
        var reset = ActionButton("Reset filters", () => { filters[index] = new(); return ShowSectionAsync(index); });
        if (items.Length == 0)
        {
            var (title, message) = index switch
            {
                0 => ("No matching apps", "Check source coverage or reset your filters."),
                1 => ("No matching events", "Changes appear after a later scan or a removal request."),
                _ => ("No matching missing registrations", "Scan again after uninstalling an app to look for changes.")
            };
            var actions = RustyUi.Toolbar(reset);
            if (index == 0) actions.Children.Add(ActionButton("Check sources", () => Navigate(3)));
            return new ScrollViewer { Content = Stack(RustyUi.Empty("\uE721", title, message), actions) };
        }
        int page = rows.GetProperty("page").GetInt32();
        int pages = rows.GetProperty("pages").GetInt32();
        var counts = Hint($"{rows.GetProperty("count").GetInt32():N0} matches");
        var list = Choices(index switch { 0 => "Installed apps", 1 => "Recorded changes", _ => "Missing registrations" });
        bool dates = filters[index].Sort == 2;
        Grid Columns(FrameworkElement title, FrameworkElement context, FrameworkElement number) =>
            RustyUi.Cells((title, 2.1), (context, 1.65), (number, index == 0 ? 1 : 1.2));
        var columns = TableHead(Columns(RustyUi.Cell(index == 0 ? "App / publisher" : "App / version", muted: true),
            RustyUi.Cell(index switch { 0 => "Method / version", 1 => "Event / source", _ => "Review / source" }, muted: true),
            RustyUi.Cell(index == 0 ? dates ? "Installed" : "Est. size" : "Recorded UTC", numeric: true, muted: true)));
        foreach (var item in items)
        {
            var info = item.GetProperty("info");
            var app = info.GetProperty("app");
            string version = Text(app, "version");
            string name = Text(app, "name");
            if (index == 0)
            {
                var estimate = dates ? Text(app, "installed") : Bytes(app.GetProperty("size"));
                var method = Text(info, "method");
                var publisher = Text(app, "publisher");
                Choice(list, Columns(Detail(name, publisher), Detail(method, version),
                    RustyUi.Cell(estimate.Length == 0 ? "—" : estimate, numeric: true, muted: estimate.Length == 0)),
                    $"{name}  {version}\n{publisher}\n{Text(info, "source")}  ·  {method}\n{estimate}".Trim());
            }
            else
            {
                var recorded = item.GetProperty("at").GetDateTimeOffset().UtcDateTime;
                var time = Stack(RustyUi.Cell($"{recorded:yyyy-MM-dd}", numeric: true),
                    RustyUi.Cell($"{recorded:HH:mm:ss}", numeric: true, muted: true));
                time.Spacing = 2;
                var label = index == 2 ? Flag(item, "ready") ? "Ready to review" : "Not available" : Text(item, "event");
                Choice(list, Columns(Detail(name, version), Detail(label, Text(info, "source")), time),
                    $"{name}  {version}\n{Text(item, "event")}  ·  {Text(info, "source")}\n{When(item, "at")}");
            }
        }
        var detail = new ScrollViewer { Padding = new(0, 0, 6, 0) };
        AutomationProperties.SetName(detail, "Selected registration details");
        list.SelectionChanged += (_, _) =>
        {
            if (list.SelectedIndex < 0) return;
            detail.Content = Details(index, status, items[list.SelectedIndex], rows.GetProperty("generation"));
            detail.ChangeView(null, 0, null, true);
        };
        list.SelectedIndex = 0;
        var choices = Below(columns, list);
        choices.RowSpacing = 4;
        return Below(Row(Pager(page, pages, load), counts, reset), Inspector(choices, detail, 1.23));
    }

    private static Grid Fact(string label, string value, bool numeric = false)
    {
        var text = numeric ? RustyUi.Cell(value, numeric: true) : Note(value);
        text.IsTextSelectionEnabled = true;
        text.TextWrapping = TextWrapping.Wrap;
        text.TextTrimming = TextTrimming.None;
        return RustyUi.Cells((Hint(label), 1), (text, 2.35));
    }

    private Border Details(int index, JsonElement status, JsonElement item, JsonElement generation)
    {
        var info = item.GetProperty("info");
        var app = info.GetProperty("app");
        string name = Text(app, "name");
        var title = Heading(name);
        title.TextWrapping = TextWrapping.Wrap;
        title.TextTrimming = TextTrimming.None;
        title.IsTextSelectionEnabled = true;
        var body = Stack(title, Hint(Text(info, "source")));
        var key = item.GetProperty("index").GetInt32();
        int sourceIndex = Array.FindIndex(status.GetProperty("sources").EnumerateArray().ToArray(), s =>
            Text(s, "id") == Text(app, "source")) + 1;
        if (index != 0)
        {
            var observation = Stack(Heading(Text(item, "event")));
            string exit = Text(item, "exit");
            observation.Children.Add(Fact("Recorded", When(item, "at")));
            if (exit.Length > 0)
                observation.Children.Add(Fact("Exit code", $"{exit} (0x{item.GetProperty("exit").GetUInt32():X8})", numeric: true));
            observation.Children.Add(Note(Text(item, "detail")));
            if (item.GetProperty("current") is { ValueKind: JsonValueKind.Object } live)
            {
                observation.Children.Add(Fact("Current scan", $"{Text(live, "name")}   ·   {Text(live, "version")}"));
                observation.Children.Add(ActionButton("Current registration", () => SourceView(0, sourceIndex, Text(app, "id"))));
            }
            if (Flag(item, "missing"))
            {
                if (Flag(item, "ready"))
                    observation.Children.Add(ActionButton("Review folders…", () => ReviewAsync(name, key, generation), true));
                else observation.Children.Add(Stack(Note(Text(item, "blocker")), ActionButton("Check sources", () => Navigate(3))));
            }
            body.Children.Add(RustyUi.Inset(observation));
        }
        foreach (var (keyName, label) in new[] { ("version", "Version"), ("publisher", "Publisher"), ("id", "Registration ID"),
            ("package", "Package"), ("installed", "Reported install date"), ("location", "Recorded location") })
        {
            string value = Text(app, keyName);
            if (value.Length != 0) body.Children.Add(Fact(label, value, keyName is "version" or "installed"));
        }
        string size = Bytes(app.GetProperty("size"));
        if (size.Length > 0) body.Children.Add(Fact("Estimated size", size, numeric: true));
        if (index == 0)
        {
            var options = Stack(Heading(Text(info, "method")), Note(Text(info, "help")));
            if (Text(status, "blocked").Length == 0)
            {
                if (!Flag(item, "complete")) options.Children.Add(Note("This source is incomplete. Scan again before direct removal."));
                var actions = RustyUi.Toolbar(ActionButton("Installed apps settings…", () => RemovalAsync(key, generation, true)));
                if (Flag(item, "direct"))
                    actions.Children.Add(ActionButton("Review uninstall…", () => RemovalAsync(key, generation, false)));
                options.Children.Add(actions);
            }
            body.Children.Add(RustyUi.Inset(options));
        }
        var tools = RustyUi.Toolbar(ActionButton("Copy name", () => CopyAsync(name)),
            ActionButton("Copy details", () => CopyAsync(Text(info, "summary"))));
        if (index != 1 || filters[1].Identity == null)
            tools.Children.Add(ActionButton("Registration history", () => SourceView(1, sourceIndex, Text(app, "id"))));
        body.Children.Add(tools);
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
        var target = Stack(Fact("App", name), Fact("Source", Text(info, "source")), Fact("Registration ID", Text(app, "id")));
        if (Text(app, "version") is { Length: > 0 } version) target.Children.Add(Fact("Version", version, numeric: true));
        if (Text(app, "publisher") is { Length: > 0 } publisher) target.Children.Add(Fact("Publisher", publisher));
        if (Text(app, "package") is { Length: > 0 } package) target.Children.Add(Fact("Package", package));
        var body = Stack(RustyUi.Inset(target));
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
        var consent = new CheckBox { HorizontalAlignment = HorizontalAlignment.Stretch,
            Content = new TextBlock { Text = "I want to uninstall this app and understand that Windows may remove its data.",
            TextWrapping = TextWrapping.Wrap } };
        if (settings) body.Children.Add(ActionButton("Copy app name", () => CopyAsync(name)));
        else
        {
            body.Children.Add(Note("Save work, close the app and back up your files. Removal can erase app data and require a restart. This cannot be undone here."));
            AutomationProperties.SetName(consent, $"I want to uninstall {name} and understand that Windows may remove its data.");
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
        var title = Heading(Text(data.GetProperty("app"), "name"));
        title.TextWrapping = TextWrapping.Wrap;
        title.MaxLines = 2;
        ToolTipService.SetToolTip(title, title.Text);
        var summary = Stack(Row(new FontIcon { Glyph = "\uE8B7" }, title, clear),
            Hint($"Inventory {When(data, "inventory_time")}   ·   Reviewed {When(data, "checked")}"),
            Hint("Candidates can contain personal or shared data. Explorer opens folders only. No files are opened or deleted."));
        if (data.GetProperty("skipped").GetInt32() > 0 || Flag(data, "limited"))
            summary.Children.Add(Note($"{Text(data, "skipped")} inaccessible, offline or redirected entries skipped." +
                (Flag(data, "limited") ? " Depth or entry limit reached." : "")));
        if (folders.Length == 0)
            return Below(summary, RustyUi.Empty("\uE8B7", "No matching unshared folders", "Other files may exist elsewhere."));
        var choices = Choices("Possible leftover folders");
        static Grid FolderRow(FrameworkElement folder, FrameworkElement totals) => RustyUi.Cells((folder, 2), (totals, 1));
        void Folder(string label, string basis, JsonElement value)
        {
            var count = value.GetProperty("count").GetInt32();
            var size = Bytes(value.GetProperty("bytes"));
            var totals = Stack(RustyUi.Cell($"{count:N0}", numeric: true), RustyUi.Cell(size, numeric: true, muted: true));
            totals.Spacing = 2;
            Choice(choices, FolderRow(Detail(label, basis), totals), $"{label}\n{basis}\n{count:N0} files  ·  {size}");
        }
        Folder("All reviewed folders", $"{folders.Length:N0} folders", data);
        foreach (var folder in folders)
            Folder(Text(folder, "path"), Text(folder, "basis"), folder);
        var locations = Below(TableHead(FolderRow(RustyUi.Cell("Folder / basis", muted: true),
            RustyUi.Cell("Files / size", numeric: true, muted: true))), choices);
        locations.RowSpacing = 4;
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
                body.Children.Add(Card(Stack(Note(path), Hint(Text(folder, "basis")),
                    RustyUi.Toolbar(ActionButton("Open folder", () => OpenAsync(selectedIndex, null)),
                        ActionButton("Copy path", () => CopyAsync(path))))));
            }
            var page = results.GetProperty("page").GetInt32();
            var pages = results.GetProperty("pages").GetInt32();
            if (pages == 0)
                body.Children.Add(RustyUi.Empty("\uE721", "No matching files",
                    query.Text.Length > 0 ? "Clear the path filter or choose another folder." : "No candidate files were recorded for this selection."));
            else
            {
                var counts = Hint($"{results.GetProperty("count").GetInt32():N0} matching files  ·  {Bytes(results.GetProperty("bytes"))}");
                body.Children.Add(Row(new Grid(), counts, Pager(page, pages, target => ShowFilesAsync(target))));
                body.Children.Add(TableHead(FileRow(RustyUi.Cell("Copy path / modified", muted: true),
                    RustyUi.Cell("Size", numeric: true, muted: true), RustyUi.Cell("Folder", muted: true))));
            }
            static Grid FileRow(FrameworkElement file, FrameworkElement size, FrameworkElement action) =>
                RustyUi.Cells((file, 3.6), (size, 1.1), (action, .62));
            foreach (var item in results.GetProperty("items").EnumerateArray())
            {
                int folder = item.GetProperty("folder").GetInt32();
                int file = item.GetProperty("file").GetInt32();
                string path = Text(item, "path");
                var copy = ActionButton("Copy path", () => CopyAsync(path));
                var open = IconButton("\uE8B7", $"Show folder for {path}");
                open.Click += async (_, _) =>
                {
                    open.IsEnabled = false;
                    try { await GuardAsync(() => OpenAsync(folder, file)); }
                    finally { open.IsEnabled = true; }
                };
                var fileLabel = selectedFolder.HasValue ? Path.GetRelativePath(Text(folders[folder], "path"), path) : path;
                var identity = Stack(new TextBlock { Text = fileLabel, TextWrapping = TextWrapping.Wrap }, Hint(When(item, "modified")));
                identity.Spacing = 2;
                copy.Content = identity;
                copy.Style = StyleFor("SubtleButtonStyle");
                copy.Padding = new(0, 4, 0, 4);
                copy.HorizontalContentAlignment = HorizontalAlignment.Stretch;
                copy.HorizontalAlignment = HorizontalAlignment.Stretch;
                ToolTipService.SetToolTip(copy, $"Copy path\n{path}");
                AutomationProperties.SetName(copy, $"Copy path: {path}. Modified: {When(item, "modified")}");
                var row = FileRow(copy, RustyUi.Cell(Bytes(item.GetProperty("bytes")), numeric: true), open);
                row.Margin = new(10, 0, 10, 0);
                body.Children.Add(row);
            }
            details.Children.Add(new ScrollViewer { Content = body, Padding = new(0, 0, 6, 4) });
        }
        choices.SelectionChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0));
        query.TextChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0, true));
        sorting.SelectionChanged += async (_, _) => await GuardAsync(() => ShowFilesAsync(0));
        choices.SelectedIndex = 0;
        return Below(summary, Inspector(locations, details, .58));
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
